//! Core-enforced forgetting of memory lines, messages, sources, spans, rules, channel items, and Brain pages (lina#95).
//! The core supplies the current turn's ordering message and checks action, target, scope, and person authority
//! before any deletion occurs.

use std::collections::BTreeSet;

use serde::Serialize;
use uuid::Uuid;

use crate::forge::Git;
use crate::memory::pages;
use crate::store::{AgentId, Store, StoreError, Transaction};

const ORDER_CTX: &str =
    "SELECT message_id, uid, conversation_id, turn_seq, turn_state, speaker, person_ref,
        content, has_own_text, prev_msg_uid, prev_msg_count
    FROM memory.forget_order_context($1)";
const LINE_INFO: &str = "SELECT l.text, coalesce(l.page_slug, ''), coalesce(l.who, ''),
        EXISTS (
            SELECT 1 FROM memory.line_sources AS s
            JOIN memory.forget_message_meta($2) AS m ON m.message_id = s.message_id
            WHERE s.line_id = l.line_id
        ) AS from_prev
    FROM memory.lines AS l
    WHERE l.line_id = $1 AND l.agent_id IN ('*', public.lina_current_agent())";
const CANDIDATE_LINES: &str = "SELECT l.line_id, l.text
    FROM memory.lines AS l
    WHERE l.agent_id IN ('*', public.lina_current_agent()) AND l.state IN ('current', 'contested')";
const PAGE_INFO: &str = "SELECT p.slug, p.title, coalesce(p.path, '')
    FROM memory.pages AS p
    WHERE p.slug = $1 AND p.agent_id IN ('*', public.lina_current_agent())";
const SOURCE_INFO: &str = "SELECT s.origin, s.kind
    FROM memory.sources AS s
    WHERE s.source_id = $1 AND s.agent_id = public.lina_current_agent()";
const SPAN_INFO: &str = "SELECT s.origin
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
    WHERE p.span_id = $1 AND p.agent_id = public.lina_current_agent()";
const RULE_INFO: &str = "SELECT coalesce(r.statement, '')
    FROM memory.standing_rules AS r
    WHERE r.rule_id = $1 AND (r.agent_id = '*' OR r.agent_id = 'agent:' || public.lina_current_agent())
    ORDER BY r.version DESC LIMIT 1";
const MSG_META: &str = "SELECT message_id, conversation_id, turn_seq, content, forgotten FROM memory.forget_message_meta($1)";

const FORGET_LINE: &str = "SELECT outcome, page_slug, page_path, in_file, page_id, line_text FROM memory.forget_line($1, $2, $3)";
const FORGET_MSG: &str =
    "SELECT outcome, conversation_id, affected_pages FROM memory.forget_message($1, $2, $3)";
const FORGET_SOURCE: &str = "SELECT outcome, affected_pages FROM memory.forget_source($1, $2, $3)";
const FORGET_SPAN: &str = "SELECT outcome, affected_pages FROM memory.forget_span($1, $2, $3)";
const FORGET_PAGE: &str =
    "SELECT outcome, page_id, page_path FROM memory.forget_page($1, $2, $3, $4)";
const FORGET_RULE: &str = "SELECT memory.forget_rule($1, $2, $3)";
const FORGET_CHAN: &str = "SELECT outcome, affected_pages FROM memory.forget_channel($1, $2, $3)";
const ENQUEUE_REPO_PURGE: &str = "SELECT memory.enqueue_repo_purge($1, $2, $3, $4, $5)";

const STOPWORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "and",
    "or",
    "but",
    "of",
    "to",
    "in",
    "on",
    "at",
    "for",
    "from",
    "by",
    "with",
    "about",
    "that",
    "this",
    "these",
    "those",
    "it",
    "its",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "i",
    "me",
    "my",
    "mine",
    "we",
    "our",
    "you",
    "your",
    "they",
    "their",
    "he",
    "she",
    "him",
    "her",
    "please",
    "just",
    "now",
    "already",
    "all",
    "every",
    "any",
    "some",
    "do",
    "does",
    "did",
    "not",
    "dont",
    "don't",
    "no",
    "never",
    "stop",
    "keep",
    "keeping",
    "remember",
    "remembering",
    "save",
    "saving",
    "store",
    "storing",
    "forget",
    "delete",
    "remove",
    "erase",
    "purge",
    "wipe",
    "scrub",
    "withdraw",
    "drop",
    "clear",
    "take",
    "out",
    "get",
    "rid",
    "memory",
    "line",
    "message",
    "source",
    "page",
    "file",
    "history",
    "versions",
    "version",
    "said",
    "told",
    "sent",
    "last",
    "turn",
    "conversation",
    "can",
    "could",
    "would",
    "should",
    "want",
    "need",
    "something",
    "anything",
    "thing",
    "stuff",
    "item",
    "record",
    "fact",
    "note",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Item,
    PageAndHistory,
}

impl Scope {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("item") => Ok(Self::Item),
            Some("page_and_history") | Some("history") => Ok(Self::PageAndHistory),
            Some(other) => Err(format!(
                "unknown scope {other:?}: use \"item\" (default) or \"page_and_history\""
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetRef {
    Line(i64),
    Message(String),
    Page(String),
    Source(i64),
    Span(i64),
    Rule(Uuid),
    Channel(i64),
}

impl TargetRef {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("line:") {
            let id = rest
                .parse::<i64>()
                .map_err(|_| format!("invalid line reference {trimmed:?}"))?;
            return Ok(Self::Line(id));
        }
        if let Some(rest) = trimmed.strip_prefix("msg:") {
            if rest.is_empty() {
                return Err("empty msg: reference".to_owned());
            }
            return Ok(Self::Message(rest.to_owned()));
        }
        if let Some(rest) = trimmed.strip_prefix("page:") {
            if rest.is_empty() {
                return Err("empty page: reference".to_owned());
            }
            return Ok(Self::Page(rest.to_owned()));
        }
        if let Some(rest) = trimmed.strip_prefix("source:") {
            let id = rest
                .parse::<i64>()
                .map_err(|_| format!("invalid source reference {trimmed:?}"))?;
            return Ok(Self::Source(id));
        }
        if let Some(rest) = trimmed.strip_prefix("span:") {
            let id = rest
                .parse::<i64>()
                .map_err(|_| format!("invalid span reference {trimmed:?}"))?;
            return Ok(Self::Span(id));
        }
        if let Some(rest) = trimmed.strip_prefix("rule:") {
            let id = rest
                .parse::<Uuid>()
                .map_err(|_| format!("invalid rule reference {trimmed:?}"))?;
            return Ok(Self::Rule(id));
        }
        if let Some(rest) = trimmed.strip_prefix("chan:") {
            let id = rest
                .parse::<i64>()
                .map_err(|_| format!("invalid channel reference {trimmed:?}"))?;
            return Ok(Self::Channel(id));
        }
        Err(format!(
            "unsupported reference {trimmed:?}: expected line:, msg:, page:, source:, span:, rule:, or chan:"
        ))
    }

    pub fn display(&self) -> String {
        match self {
            Self::Line(id) => format!("line:{id}"),
            Self::Message(uid) => format!("msg:{uid}"),
            Self::Page(slug) => format!("page:{slug}"),
            Self::Source(id) => format!("source:{id}"),
            Self::Span(id) => format!("span:{id}"),
            Self::Rule(id) => format!("rule:{id}"),
            Self::Channel(id) => format!("chan:{id}"),
        }
    }
}

#[derive(Debug)]
struct Order {
    message_id: i64,
    uid: String,
    conversation_id: Uuid,
    turn_state: String,
    speaker: String,
    person_ref: String,
    content: String,
    has_own_text: bool,
    prev_msg_uid: Option<String>,
    prev_msg_count: i32,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub forgotten: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub already_forgotten: Vec<String>,
    pub reason: &'static str,
}

#[derive(Debug)]
pub enum ForgetError {
    Refused { message: String, clarify: bool },
    Repo(String),
    Store(StoreError),
}

impl ForgetError {
    fn refuse(message: impl Into<String>, clarify: bool) -> Self {
        Self::Refused {
            message: message.into(),
            clarify,
        }
    }
}

impl From<StoreError> for ForgetError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<tokio_postgres::Error> for ForgetError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

struct RepoWork {
    purged_pages: Vec<(i64, Option<String>, bool)>,
    in_file_lines: Vec<(String, String)>,
    sync_refinements: bool,
}

/// Executes an authorized forget request for `refs` under `scope`, using the core-supplied ordering
/// message of `turn`. Never allows the caller to substitute the ordering message or expand scope.
pub async fn run(
    store: &Store,
    forge: Option<&Git>,
    agent: &AgentId,
    turn: Uuid,
    refs: &[TargetRef],
    scope: Scope,
) -> Result<Outcome, ForgetError> {
    if refs.is_empty() {
        return Err(ForgetError::refuse(
            "no target reference was given; ask the person what to forget",
            true,
        ));
    }
    let mut unique_refs = Vec::new();
    for r in refs {
        if !unique_refs.contains(r) {
            unique_refs.push(r.clone());
        }
    }

    let mut refusal: Option<ForgetError> = None;
    let res = store
        .scoped(agent, async |tx| {
            tx.batch_execute("SAVEPOINT forget_batch").await?;
            match run_tx(tx, turn, &unique_refs, scope).await {
                Ok(out) => {
                    tx.batch_execute("RELEASE SAVEPOINT forget_batch").await?;
                    Ok(Some(out))
                }
                Err(ForgetError::Refused { message, clarify }) => {
                    tx.batch_execute("ROLLBACK TO SAVEPOINT forget_batch")
                        .await?;
                    tx.batch_execute("RELEASE SAVEPOINT forget_batch").await?;
                    refusal = Some(ForgetError::Refused { message, clarify });
                    Ok(None)
                }
                Err(ForgetError::Repo(message)) => {
                    tx.batch_execute("ROLLBACK TO SAVEPOINT forget_batch")
                        .await?;
                    tx.batch_execute("RELEASE SAVEPOINT forget_batch").await?;
                    refusal = Some(ForgetError::Repo(message));
                    Ok(None)
                }
                Err(ForgetError::Store(e)) => Err(e),
            }
        })
        .await;

    let outcome = match (res, refusal) {
        (_, Some(err)) => return Err(err),
        (Ok(Some(out)), None) => out,
        (Ok(None), None) => {
            return Err(ForgetError::refuse("nothing was forgotten", false));
        }
        (Err(e), None) => return Err(ForgetError::Store(e)),
    };

    if let Some(forge) = forge {
        pages::drain_pending_repo_purges(store, forge)
            .await
            .map_err(|error| {
                ForgetError::Repo(format!(
                    "brain repository cleanup is pending retry: {error}"
                ))
            })?;
    }

    Ok(outcome)
}

async fn run_tx(
    tx: &Transaction<'_>,
    turn: Uuid,
    refs: &[TargetRef],
    scope: Scope,
) -> Result<Outcome, ForgetError> {
    let mut repo_work = RepoWork {
        purged_pages: Vec::new(),
        in_file_lines: Vec::new(),
        sync_refinements: false,
    };
    let order = load_order(tx, turn).await?;
    validate_order(&order, refs, scope)?;

    let explicit = explicit_refs(&order.content);
    for target in refs {
        authorize_target(tx, &order, scope, target, &explicit, refs).await?;
    }

    let mut forgotten = Vec::new();
    let mut already_forgotten = Vec::new();

    for target in refs {
        match target {
            TargetRef::Line(id) => {
                let row = tx
                    .query_one(FORGET_LINE, &[id, &order.message_id, &order.person_ref])
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let in_file: bool = row.get(3);
                        let page_path: Option<String> = row.get(2);
                        let line_text: Option<String> = row.get(5);
                        if in_file && let (Some(path), Some(text)) = (page_path, line_text) {
                            repo_work
                                .in_file_lines
                                .push((path, pages::line_digest(&text)));
                        }
                        repo_work.sync_refinements = true;
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found in readable memory", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Message(uid) => {
                let row = tx
                    .query_one(FORGET_MSG, &[uid, &order.message_id, &order.person_ref])
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let affected: Vec<i64> = row.get(2);
                        if !affected.is_empty() {
                            repo_work.sync_refinements = true;
                        }
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "is_order" => {
                        return Err(ForgetError::refuse(
                            "cannot forget the message that requested deletion",
                            false,
                        ));
                    }
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Source(id) => {
                let row = tx
                    .query_one(FORGET_SOURCE, &[id, &order.message_id, &order.person_ref])
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let affected: Vec<i64> = row.get(1);
                        if !affected.is_empty() {
                            repo_work.sync_refinements = true;
                        }
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Span(id) => {
                let row = tx
                    .query_one(FORGET_SPAN, &[id, &order.message_id, &order.person_ref])
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let affected: Vec<i64> = row.get(1);
                        if !affected.is_empty() {
                            repo_work.sync_refinements = true;
                        }
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Page(slug) => {
                let include_history = scope == Scope::PageAndHistory;
                let row = tx
                    .query_one(
                        FORGET_PAGE,
                        &[slug, &include_history, &order.message_id, &order.person_ref],
                    )
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let page_id: i64 = row.get(1);
                        let page_path: Option<String> = row.get(2);
                        repo_work
                            .purged_pages
                            .push((page_id, page_path, include_history));
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Rule(id) => {
                let status: String = tx
                    .query_one(FORGET_RULE, &[id, &order.message_id, &order.person_ref])
                    .await?
                    .get(0);
                match status.as_str() {
                    "forgotten" => forgotten.push(target.display()),
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
            TargetRef::Channel(id) => {
                let row = tx
                    .query_one(FORGET_CHAN, &[id, &order.message_id, &order.person_ref])
                    .await?;
                let status: String = row.get(0);
                match status.as_str() {
                    "forgotten" => {
                        let affected: Vec<i64> = row.get(1);
                        if !affected.is_empty() {
                            repo_work.sync_refinements = true;
                        }
                        forgotten.push(target.display());
                    }
                    "already_forgotten" => already_forgotten.push(target.display()),
                    "unauthorized" => {
                        return Err(ForgetError::refuse(
                            format!("not authorized to forget {}", target.display()),
                            false,
                        ));
                    }
                    _ => {
                        return Err(ForgetError::refuse(
                            format!("{} was not found", target.display()),
                            true,
                        ));
                    }
                }
            }
        }
    }

    for (page_id, page_path, include_history) in repo_work.purged_pages {
        tx.execute(
            ENQUEUE_REPO_PURGE,
            &[
                &"page",
                &Some(page_id),
                &page_path,
                &include_history,
                &None::<String>,
            ],
        )
        .await?;
    }
    for (page_path, line_digest) in repo_work.in_file_lines {
        tx.execute(
            ENQUEUE_REPO_PURGE,
            &[
                &"line",
                &None::<i64>,
                &Some(page_path),
                &false,
                &Some(line_digest),
            ],
        )
        .await?;
    }
    if repo_work.sync_refinements {
        tx.execute(
            ENQUEUE_REPO_PURGE,
            &[
                &"sync",
                &None::<i64>,
                &None::<String>,
                &false,
                &None::<String>,
            ],
        )
        .await?;
    }

    Ok(Outcome {
        forgotten,
        already_forgotten,
        reason: "forgotten",
    })
}

async fn load_order(tx: &Transaction<'_>, turn: Uuid) -> Result<Order, ForgetError> {
    let Some(row) = tx.query_opt(ORDER_CTX, &[&turn]).await? else {
        return Err(ForgetError::refuse(
            "this turn holds no live message from the person to authorize forgetting",
            false,
        ));
    };
    Ok(Order {
        message_id: row.get(0),
        uid: row.get(1),
        conversation_id: row.get(2),
        turn_state: row.get(4),
        speaker: row.get(5),
        person_ref: row.get(6),
        content: row.get(7),
        has_own_text: row.get(8),
        prev_msg_uid: row.get(9),
        prev_msg_count: row.get(10),
    })
}

fn validate_order(order: &Order, refs: &[TargetRef], scope: Scope) -> Result<(), ForgetError> {
    if order.turn_state != "running" {
        return Err(ForgetError::refuse(
            "stale turn: forgetting requires the person's current active turn",
            false,
        ));
    }
    if order.speaker != "owner" || !order.has_own_text {
        return Err(ForgetError::refuse(
            "only the person's own message can authorize forgetting",
            false,
        ));
    }
    if !has_forget_intent(&order.content) {
        return Err(ForgetError::refuse(
            "the person's message does not request forgetting or deleting anything",
            false,
        ));
    }
    if scope == Scope::PageAndHistory {
        if !refs.iter().all(|r| matches!(r, TargetRef::Page(_))) {
            return Err(ForgetError::refuse(
                "scope page_and_history applies only to page: references",
                false,
            ));
        }
        if !asks_history(&order.content) {
            return Err(ForgetError::refuse(
                "the person did not explicitly request deleting the page's history",
                false,
            ));
        }
    }
    Ok(())
}

async fn authorize_target(
    tx: &Transaction<'_>,
    order: &Order,
    scope: Scope,
    target: &TargetRef,
    explicit: &BTreeSet<TargetRef>,
    all_refs: &[TargetRef],
) -> Result<(), ForgetError> {
    if let TargetRef::Message(uid) = target
        && uid == &order.uid
    {
        return Err(ForgetError::refuse(
            "cannot forget the message that requested deletion",
            false,
        ));
    }

    if !explicit.is_empty() {
        if !explicit.contains(target) {
            return Err(ForgetError::refuse(
                format!(
                    "{} was not designated in the person's message; a proposal cannot expand an explicit selection",
                    target.display()
                ),
                false,
            ));
        }
        return Ok(());
    }

    let lower = order.content.to_ascii_lowercase();
    let deictic = is_deictic(&lower);
    let terms = significant_terms(&lower);

    match target {
        TargetRef::Message(uid) => {
            if deictic {
                if order.prev_msg_count == 1 && order.prev_msg_uid.as_deref() == Some(uid.as_str())
                {
                    return Ok(());
                }
                return Err(ForgetError::refuse(
                    "ambiguous target: 'this' only resolves to a single unambiguous message from the immediately preceding turn of the current conversation; ask the person to clarify",
                    true,
                ));
            }
            if !asks_source(&lower) {
                return Err(ForgetError::refuse(
                    "deleting a source message requires explicit designation of the message or source",
                    false,
                ));
            }
            let Some(meta) = tx.query_opt(MSG_META, &[uid]).await? else {
                return Ok(());
            };
            let msg_conv: Option<Uuid> = meta.get(1);
            let msg_text: String = meta.get(3);
            let msg_lower = msg_text.to_ascii_lowercase();
            let matched = terms
                .iter()
                .filter(|t| msg_lower.contains(t.as_str()))
                .count();
            if matched == 0 && msg_conv != Some(order.conversation_id) {
                return Err(ForgetError::refuse(
                    "the person's message does not unambiguously designate this message; ask the person to clarify",
                    true,
                ));
            }
            if matched == 0 {
                return Err(ForgetError::refuse(
                    "the person's message does not identify which message to delete; ask the person to clarify",
                    true,
                ));
            }
            Ok(())
        }
        TargetRef::Line(id) => {
            let prev = order.prev_msg_uid.as_deref().unwrap_or("");
            let Some(row) = tx.query_opt(LINE_INFO, &[id, &prev]).await? else {
                return Ok(());
            };
            let text: String = row.get(0);
            let from_prev: bool = row.get(3);
            if deictic {
                if order.prev_msg_count == 1 && from_prev {
                    return Ok(());
                }
                return Err(ForgetError::refuse(
                    "ambiguous target: 'this' only resolves to an item from the immediately preceding turn of the current conversation; ask the person to clarify",
                    true,
                ));
            }
            let line_lower = text.to_ascii_lowercase();
            let matched: Vec<&String> = terms
                .iter()
                .filter(|t| line_lower.contains(t.as_str()))
                .collect();
            if matched.is_empty() {
                return Err(ForgetError::refuse(
                    "the person's message does not match the proposed memory line; ask the person to clarify",
                    true,
                ));
            }
            // Check ambiguity against other readable lines matching all the same significant terms.
            let others = tx.query(CANDIDATE_LINES, &[]).await?;
            let matching_ids: Vec<i64> = others
                .iter()
                .filter_map(|r| {
                    let cid: i64 = r.get(0);
                    let ctext = r.get::<_, String>(1).to_ascii_lowercase();
                    matched
                        .iter()
                        .all(|t| ctext.contains(t.as_str()))
                        .then_some(cid)
                })
                .collect();
            if matching_ids.len() > 1
                && !matching_ids
                    .iter()
                    .all(|cid| all_refs.contains(&TargetRef::Line(*cid)))
            {
                return Err(ForgetError::refuse(
                    "the person's request matches multiple memory lines; ask the person which one to forget",
                    true,
                ));
            }
            Ok(())
        }
        TargetRef::Page(slug) => {
            if !asks_page(&lower) {
                return Err(ForgetError::refuse(
                    "deleting a page requires explicitly designating the page",
                    false,
                ));
            }
            let Some(row) = tx.query_opt(PAGE_INFO, &[slug]).await? else {
                return Ok(());
            };
            let title: String = row.get(1);
            let path: String = row.get(2);
            let slug_l = slug.to_ascii_lowercase();
            let title_l = title.to_ascii_lowercase();
            let path_l = path.to_ascii_lowercase();
            let names_page = lower.contains(&slug_l)
                || (!title_l.is_empty() && lower.contains(&title_l))
                || (!path_l.is_empty() && lower.contains(&path_l));
            if !names_page {
                return Err(ForgetError::refuse(
                    "the person's message does not name this page; ask the person to clarify",
                    true,
                ));
            }
            let _ = scope;
            Ok(())
        }
        TargetRef::Source(id) => {
            if !asks_source(&lower) {
                return Err(ForgetError::refuse(
                    "deleting a kept source requires explicit designation",
                    false,
                ));
            }
            let Some(row) = tx.query_opt(SOURCE_INFO, &[id]).await? else {
                return Ok(());
            };
            let origin: String = row.get(0);
            let origin_l = origin.to_ascii_lowercase();
            if terms.iter().any(|t| origin_l.contains(t.as_str())) {
                Ok(())
            } else {
                Err(ForgetError::refuse(
                    "the person's message does not identify this source; ask the person to clarify",
                    true,
                ))
            }
        }
        TargetRef::Span(id) => {
            if !asks_source(&lower) && !lower.contains("span") && !lower.contains("passage") {
                return Err(ForgetError::refuse(
                    "deleting a kept span requires explicit designation",
                    false,
                ));
            }
            let Some(row) = tx.query_opt(SPAN_INFO, &[id]).await? else {
                return Ok(());
            };
            let origin: String = row.get(0);
            let origin_l = origin.to_ascii_lowercase();
            if terms.iter().any(|t| origin_l.contains(t.as_str())) {
                Ok(())
            } else {
                Err(ForgetError::refuse(
                    "the person's message does not identify this span; ask the person to clarify",
                    true,
                ))
            }
        }
        TargetRef::Rule(id) => {
            let Some(row) = tx.query_opt(RULE_INFO, &[id]).await? else {
                return Ok(());
            };
            let stmt = row.get::<_, String>(0).to_ascii_lowercase();
            if terms.iter().any(|t| stmt.contains(t.as_str())) {
                Ok(())
            } else {
                Err(ForgetError::refuse(
                    "the person's message does not identify this rule; ask the person to clarify",
                    true,
                ))
            }
        }
        TargetRef::Channel(_) => Err(ForgetError::refuse(
            "deleting a channel message requires an explicit chan: reference",
            true,
        )),
    }
}

fn explicit_refs(text: &str) -> BTreeSet<TargetRef> {
    let mut found = BTreeSet::new();
    for raw in text.split_whitespace() {
        let token = raw
            .trim_start_matches(['(', '[', '{', '"', '\'', '`'])
            .trim_end_matches([',', '.', ';', '!', '?', ')', ']', '}', '"', '\'', '`']);
        if let Ok(parsed) = TargetRef::parse(token) {
            found.insert(parsed);
        }
    }
    found
}

fn has_forget_intent(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let negated = [
        "do not forget",
        "don't forget",
        "dont forget",
        "never forget",
        "do not delete",
        "don't delete",
        "dont delete",
        "do not remove",
        "don't remove",
        "dont remove",
        "do not erase",
        "don't erase",
        "dont erase",
    ];
    if negated.iter().any(|p| lower.contains(p)) {
        return false;
    }
    let phrases = [
        "do not keep",
        "don't keep",
        "dont keep",
        "do not remember",
        "don't remember",
        "dont remember",
        "do not save",
        "don't save",
        "dont save",
        "do not store",
        "don't store",
        "dont store",
        "stop keeping",
        "stop remembering",
        "take out",
        "wipe out",
        "get rid of",
    ];
    if phrases.iter().any(|p| lower.contains(p)) {
        return true;
    }
    let verbs = [
        "forget", "delete", "remove", "erase", "purge", "wipe", "scrub", "withdraw", "drop",
        "clear",
    ];
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| verbs.contains(&w))
}

fn asks_history(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "history",
        "all versions",
        "every version",
        "past versions",
        "prior versions",
        "from git",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn asks_source(lower: &str) -> bool {
    [
        "message",
        "source",
        "turn",
        "conversation",
        "what i said",
        "what i just said",
        "attachment",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn asks_page(lower: &str) -> bool {
    ["page", "file", "wiki", "document"]
        .iter()
        .any(|p| lower.contains(p))
}

fn is_deictic(lower: &str) -> bool {
    [
        "do not keep this",
        "don't keep this",
        "dont keep this",
        "forget this",
        "delete this",
        "remove this",
        "erase this",
        "what i just said",
        "that last message",
        "the last message",
        "my last message",
        "this message",
        "that message",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn significant_terms(lower: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        let w = word.trim_matches(['_', '-']);
        if w.len() >= 3 && !STOPWORDS.contains(&w) && !terms.iter().any(|t| t == w) {
            terms.push(w.to_owned());
        }
    }
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_accepts_clear_forget_and_rejects_reads_and_negations() {
        assert!(has_forget_intent("Forget line:12"));
        assert!(has_forget_intent("Do not keep this."));
        assert!(has_forget_intent(
            "Please delete page:notes and its history."
        ));
        assert!(!has_forget_intent("Show me line:12"));
        assert!(!has_forget_intent("What did I say about bees?"));
        assert!(!has_forget_intent("Do not forget my dentist appointment."));
        assert!(!has_forget_intent("Keep line:12 in memory."));
    }

    #[test]
    fn parses_explicit_refs_with_trailing_punctuation() {
        let refs = explicit_refs("Please forget line:12, msg:alpha:u1, and page:notes.");
        assert!(refs.contains(&TargetRef::Line(12)));
        assert!(refs.contains(&TargetRef::Message("alpha:u1".into())));
        assert!(refs.contains(&TargetRef::Page("notes".into())));
        assert_eq!(refs.len(), 3);
    }
}
