//! Core-enforced forgetting of memory lines, messages, sources, spans, rules, channel items, and Brain pages (lina#95).
//! The core supplies the current turn's ordering message and checks action, target, scope, and person authority
//! before any deletion occurs.

pub mod withdrawn;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use uuid::Uuid;

use crate::channels::{intake::LOCK as INTAKE_LOCK, records as channels};
use crate::events;
use crate::forge::Git;
use crate::memory::{impact, pages};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::records;

pub(super) mod korean;

/// Every forget holds this from before its first row lock until it commits. A transaction that may wake a goal takes it
/// before `events::LOCK`: a wake marks the messages it quotes, and a forget holds this lock and such a message when it asks
/// for `events::LOCK`.
pub(crate) const LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))";

const LOCK_SHARED: &str =
    "SELECT pg_advisory_xact_lock_shared(hashtextextended('talk.forget_quoted_results', 0))";

const ORDER_CTX: &str =
    "SELECT message_id, uid, conversation_id, turn_seq, turn_state, speaker, person_ref,
        content, has_own_text, prev_msg_uid, prev_msg_count
    FROM memory.forget_order_context($1)";
const CANDIDATE_LINES: &str = "SELECT l.line_id, l.text
    FROM memory.lines AS l
    WHERE l.agent_id IN ('*', public.lina_current_agent()) AND l.state IN ('current', 'contested')";

const LINE_SOURCES: &str = "SELECT DISTINCT message_id FROM memory.line_sources WHERE line_id = $1";
const PAGE_NAMED: &str = "SELECT EXISTS (SELECT FROM memory.pages WHERE slug = $1)
    OR EXISTS (SELECT FROM memory.forgotten WHERE kind LIKE 'page%' AND target_key = $1)";
const FORGET_LINE: &str = "SELECT outcome, page_slug, page_path, in_file, page_id, line_text FROM memory.forget_line($1, $2, $3, $4)";
const FORGET_SOURCE: &str = "SELECT outcome, affected_pages FROM memory.forget_source($1, $2, $3)";
const FORGET_SPAN: &str = "SELECT outcome, affected_pages FROM memory.forget_span($1, $2, $3)";
const FORGET_PAGE: &str =
    "SELECT outcome, page_id, page_path FROM memory.forget_page($1, $2, $3, $4)";
const FORGET_RULE: &str = "SELECT memory.forget_rule($1, $2, $3)";
const FORGET_STYLE: &str = "SELECT memory.forget_style($1, $2, $3)";
const FORGET_CHAN: &str = "SELECT outcome, affected_pages FROM memory.forget_channel($1, $2, $3)";
const ENQUEUE_REPO_PURGE: &str = "SELECT memory.enqueue_repo_purge($1, $2, $3, $4, $5)";
const MARK: &str =
    "SELECT forget_count, max_forget_id, shared_count, shared_mark FROM memory.forget_mark()";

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

const NOT_KEPT: &[&str] = &[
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
];

pub(super) const UNCLEAR: &str = "Nothing was erased. Ask whether to delete what is already kept, or only to stop keeping it from now on (the exclude tool).";
pub(super) const OUTSIDE_CONTROL: &str = "Text already sent to a model provider, another person or another app is outside LINA's control.";
const BACKUPS: &str = "A backup made before now holds a copy until it expires, at most 30 days.";
const SESSION_FILES: &str =
    "Working files of the engine's session may hold a copy for at most 25 hours.";
const LONG_RESULTS: &str =
    "A long tool result saved as a file may hold a copy until it is removed, at most 30 days.";
const BRAIN_HISTORY: &str = "The Brain repository still holds a copy; its purge is queued.";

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
    Style(Uuid),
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
        if let Some(rest) = trimmed.strip_prefix("style:") {
            let id = rest
                .parse::<Uuid>()
                .map_err(|_| format!("invalid style reference {trimmed:?}"))?;
            return Ok(Self::Style(id));
        }
        if let Some(rest) = trimmed.strip_prefix("chan:") {
            let id = rest
                .parse::<i64>()
                .map_err(|_| format!("invalid channel reference {trimmed:?}"))?;
            return Ok(Self::Channel(id));
        }
        Err(format!(
            "unsupported reference {trimmed:?}: expected line:, msg:, page:, source:, span:, rule:, style:, or chan:"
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
            Self::Style(id) => format!("style:{id}"),
            Self::Channel(id) => format!("chan:{id}"),
        }
    }
}

#[derive(Debug)]
pub(super) struct Order {
    pub(super) message_id: i64,
    uid: String,
    turn_state: String,
    speaker: String,
    pub(super) person_ref: String,
    pub(super) content: String,
    has_own_text: bool,
    pub(super) prev_msg_uid: Option<String>,
    prev_msg_count: i32,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub forgotten: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub already_forgotten: Vec<String>,
    pub reason: &'static str,
    /// Managed records that still hold the detail on their own: a forgotten line's source messages.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub still_kept: Vec<String>,
    /// Copies out of every reader's reach that a later cleanup erases.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<&'static str>,
    pub outside_control: &'static str,
}

#[derive(Debug)]
pub enum ForgetError {
    Refused { message: String, clarify: bool },
    Repo(String),
    Store(StoreError),
}

impl ForgetError {
    pub(super) fn refuse(message: impl Into<String>, clarify: bool) -> Self {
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

#[derive(Default)]
struct RepoWork {
    purged_pages: Vec<(i64, Option<String>, bool)>,
    in_file_lines: Vec<(String, String)>,
    sync_refinements: bool,
}

/// Keeps forgets out until `tx` ends, for a writer that puts the text of a summary or message in a goal digest or note, or
/// receipts it, before it holds `events::LOCK`, or that locks lines, summaries and messages in another order. Call it
/// before locking any row.
pub(crate) async fn hold_off(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(LOCK_SHARED, &[]).await?;
    Ok(())
}

/// Snapshot of visible forget-ledger writes and shared invalidations so in-flight search/open results revalidate before delivery.
pub async fn mark(tx: &Transaction<'_>) -> Result<(i64, i64, i64, i64), StoreError> {
    let row = tx.query_one(MARK, &[]).await?;
    Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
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

    let mut outcome = match (res, refusal) {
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
    if !outcome.forgotten.is_empty() {
        outcome.pending = vec![SESSION_FILES, LONG_RESULTS, BACKUPS];
        if pages::has_pending_repo_purge(store).await? {
            outcome.pending.push(BRAIN_HISTORY);
        }
    }

    Ok(outcome)
}

async fn run_tx(
    tx: &Transaction<'_>,
    turn: Uuid,
    refs: &[TargetRef],
    scope: Scope,
) -> Result<Outcome, ForgetError> {
    let mut repo_work = RepoWork::default();
    let order = load_order(tx, turn).await?;
    validate_order(&order, refs, scope)?;

    let explicit = explicit_refs(&order.content);
    if explicit.is_empty() && refs.len() != 1 {
        return Err(ForgetError::refuse(
            "Ask which item the person wants to forget.",
            true,
        ));
    }
    let mut expected_line = None;
    for target in refs {
        expected_line = authorize_target(tx, &order, target, &explicit).await?;
    }

    // Serialize mutations before any target row or page lock so concurrent batch
    // forgets cannot deadlock against talk.forget_quoted_results' advisory lock.
    tx.execute(LOCK, &[]).await?;
    // A saved edit takes its message and then the events lock, so every message comes first. The events lock keeps out a wake
    // that would store a summary this forget is about to withdraw. A binding takes the events lock and then the graph. The
    // opening of a proposal's card takes the events lock before the proposal's row. An appraisal locks the messages it read
    // and then the agent's bond, which the first forgotten message locks too (lina#179).
    let uids: Vec<&str> = refs
        .iter()
        .filter_map(|target| match target {
            TargetRef::Message(uid) => Some(uid.as_str()),
            _ => None,
        })
        .collect();
    if let Some(uid) = records::lock_to_forget(tx, &uids).await? {
        return Err(not_permitted(&TargetRef::Message(uid)));
    }
    // Storing a changed outside message holds its row and takes the events lock when it commits (lina#1595). A batch stores
    // its messages in the order they came, so the intake lock keeps it out while these rows are taken by id.
    let outside: Vec<i64> = refs
        .iter()
        .filter_map(|target| match target {
            TargetRef::Channel(id) => Some(*id),
            _ => None,
        })
        .collect();
    if !outside.is_empty() {
        tx.execute(INTAKE_LOCK, &[]).await?;
        tx.execute(channels::LOCK_NAMED, &[&outside]).await?;
    }
    tx.execute(events::LOCK, &[]).await?;
    tx.execute(impact::LOCK_GRAPH, &[]).await?;

    // Record each explicit child before deleting a parent can cascade through it.
    let mut plan: Vec<_> = refs.iter().enumerate().collect();
    plan.sort_by_key(|(_, target)| match target {
        TargetRef::Line(_) => 0,
        TargetRef::Span(_) => 1,
        TargetRef::Source(_) | TargetRef::Rule(_) | TargetRef::Style(_) => 2,
        TargetRef::Message(_) | TargetRef::Page(_) | TargetRef::Channel(_) => 3,
    });
    let mut sources = Vec::new();
    for target in refs {
        if let TargetRef::Line(id) = target {
            sources.extend(line_sources(tx, *id).await?);
        }
    }
    let mut removed = vec![false; refs.len()];
    for (index, target) in plan {
        let by = OrderedBy {
            message: Some(order.message_id),
            person: &order.person_ref,
            expected_line: expected_line.as_deref(),
        };
        match erase(tx, target, scope, &by, &mut repo_work)
            .await?
            .as_str()
        {
            "forgotten" => removed[index] = true,
            "already_forgotten" => {}
            "is_order" => {
                return Err(ForgetError::refuse(
                    "cannot forget the message that requested deletion",
                    false,
                ));
            }
            _ => {
                return Err(not_permitted(target));
            }
        }
    }
    let mut forgotten = Vec::new();
    let mut already_forgotten = Vec::new();
    for (target, changed) in refs.iter().zip(removed) {
        if changed {
            forgotten.push(target.display());
        } else {
            already_forgotten.push(target.display());
        }
    }

    enqueue_purges(tx, repo_work).await?;

    let still_kept = records::live_uids(tx, &sources)
        .await?
        .into_iter()
        .map(|uid| format!("msg:{uid}"))
        .collect();

    Ok(Outcome {
        forgotten,
        already_forgotten,
        reason: "forgotten",
        still_kept,
        pending: Vec::new(),
        outside_control: OUTSIDE_CONTROL,
    })
}

/// Who ordered an erasure. No message is a restore replaying one the person ordered after the backup was taken.
struct OrderedBy<'a> {
    message: Option<i64>,
    person: &'a str,
    expected_line: Option<&'a str>,
}

/// Erases one target and adds what the Brain repository still has to drop to `work`. Answers the store's outcome.
async fn erase(
    tx: &Transaction<'_>,
    target: &TargetRef,
    scope: Scope,
    by: &OrderedBy<'_>,
    work: &mut RepoWork,
) -> Result<String, StoreError> {
    let include_history = scope == Scope::PageAndHistory;
    let (message, person) = (&by.message, &by.person);
    let row = match target {
        TargetRef::Line(id) => {
            tx.query_one(FORGET_LINE, &[id, message, person, &by.expected_line])
                .await?
        }
        TargetRef::Message(uid) => records::forget(tx, uid, (*message, person)).await?,
        TargetRef::Source(id) => tx.query_one(FORGET_SOURCE, &[id, message, person]).await?,
        TargetRef::Span(id) => tx.query_one(FORGET_SPAN, &[id, message, person]).await?,
        TargetRef::Page(slug) => {
            tx.query_one(FORGET_PAGE, &[slug, &include_history, message, person])
                .await?
        }
        TargetRef::Rule(id) => {
            // First, because forgetting the rule clears which message it was said in.
            records::forget_rule_calls(tx, *id).await?;
            tx.query_one(FORGET_RULE, &[id, message, person]).await?
        }
        TargetRef::Style(id) => tx.query_one(FORGET_STYLE, &[id, message, person]).await?,
        TargetRef::Channel(id) => tx.query_one(FORGET_CHAN, &[id, message, person]).await?,
    };
    let outcome: String = row.get(0);
    if outcome != "forgotten" {
        return Ok(outcome);
    }
    match target {
        TargetRef::Line(_) => {
            let page_path: Option<String> = row.get("page_path");
            let line_text: Option<String> = row.get("line_text");
            if row.get::<_, bool>("in_file")
                && let (Some(path), Some(text)) = (page_path, line_text)
            {
                work.in_file_lines.push((path, pages::line_digest(&text)));
            }
            work.sync_refinements = true;
        }
        TargetRef::Page(_) => {
            work.purged_pages
                .push((row.get("page_id"), row.get("page_path"), include_history));
        }
        TargetRef::Message(_)
        | TargetRef::Source(_)
        | TargetRef::Span(_)
        | TargetRef::Channel(_) => {
            work.sync_refinements |= !row.get::<_, Vec<i64>>("affected_pages").is_empty();
        }
        TargetRef::Rule(_) | TargetRef::Style(_) => {}
    }
    Ok(outcome)
}

async fn enqueue_purges(tx: &Transaction<'_>, repo_work: RepoWork) -> Result<(), StoreError> {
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
    Ok(())
}

async fn line_sources(tx: &Transaction<'_>, line: i64) -> Result<Vec<i64>, StoreError> {
    let rows = tx.query(LINE_SOURCES, &[&line]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

pub(super) async fn load_order(tx: &Transaction<'_>, turn: Uuid) -> Result<Order, ForgetError> {
    let Some(row) = tx.query_opt(ORDER_CTX, &[&turn]).await? else {
        return Err(ForgetError::refuse(
            "this turn holds no live message from the person to authorize forgetting",
            false,
        ));
    };
    Ok(Order {
        message_id: row.get(0),
        uid: row.get(1),
        turn_state: row.get(4),
        speaker: row.get(5),
        person_ref: row.get(6),
        content: row.get(7),
        has_own_text: row.get(8),
        prev_msg_uid: row.get(9),
        prev_msg_count: row.get(10),
    })
}

/// Whether the turn is open and answers the person's own words.
pub(super) fn validate_speaker(order: &Order) -> Result<(), ForgetError> {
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
    Ok(())
}

fn validate_order(order: &Order, refs: &[TargetRef], scope: Scope) -> Result<(), ForgetError> {
    validate_speaker(order)?;
    match request(&order.content) {
        Request::Forget => {}
        Request::Unclear => return Err(ForgetError::refuse(UNCLEAR, true)),
        Request::None => {
            return Err(ForgetError::refuse(
                "the person's message does not request forgetting or deleting anything",
                false,
            ));
        }
    }
    let lower = order
        .content
        .trim()
        .trim_end_matches(['.', '!'])
        .to_ascii_lowercase();
    if korean::command(&lower).is_some()
        && !explicit_refs(&order.content).is_empty()
        && !korean::names_only_references(&lower)
    {
        return Err(ForgetError::refuse(
            "Ask which item the person wants to forget.",
            true,
        ));
    }
    if scope == Scope::Item && asks_history(&order.content) {
        return Err(ForgetError::refuse(
            "the requested scope does not match",
            true,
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

fn not_permitted(target: &TargetRef) -> ForgetError {
    ForgetError::refuse(
        format!(
            "Cannot forget {}. Check the reference and your permissions.",
            target.display()
        ),
        true,
    )
}

async fn authorize_target(
    tx: &Transaction<'_>,
    order: &Order,
    target: &TargetRef,
    explicit: &BTreeSet<TargetRef>,
) -> Result<Option<String>, ForgetError> {
    if let TargetRef::Message(uid) = target
        && uid == &order.uid
    {
        return Err(ForgetError::refuse(
            "cannot forget the message that requested deletion",
            false,
        ));
    }

    if !explicit.is_empty() {
        // `page:나는` names the page `나는` when there is or was one, and otherwise `나` with a particle.
        for whole in order.content.split_whitespace().filter_map(as_written) {
            if let (TargetRef::Page(name), TargetRef::Page(slug)) = (&whole, target)
                && name.starts_with(slug.as_str())
                && !explicit.contains(&whole)
                && tx.query_one(PAGE_NAMED, &[name]).await?.get(0)
            {
                if name == slug {
                    return Ok(None);
                }
                return Err(ForgetError::refuse(
                    "Ask which item the person wants to forget.",
                    true,
                ));
            }
        }
        if !explicit.contains(target) {
            return Err(ForgetError::refuse(
                format!(
                    "{} was not designated in the person's message; a proposal cannot expand an explicit selection",
                    target.display()
                ),
                false,
            ));
        }
        return Ok(None);
    }

    let lower = order
        .content
        .trim()
        .trim_end_matches(['.', '!'])
        .to_ascii_lowercase();
    if let Some(command) = korean::command(&lower) {
        return match target {
            TargetRef::Message(uid)
                if korean::is_previous_message(command.object)
                    && order.prev_msg_count == 1
                    && order.prev_msg_uid.as_ref() == Some(uid) =>
            {
                Ok(None)
            }
            _ => Err(ForgetError::refuse(
                "Ask which item the person wants to forget.",
                true,
            )),
        };
    }
    let terms = significant_terms(&lower);
    if is_deictic(&lower) {
        if let TargetRef::Message(uid) = target
            && order.prev_msg_count == 1
            && order.prev_msg_uid.as_ref() == Some(uid)
        {
            return Ok(None);
        }
    } else if let TargetRef::Line(id) = target
        && !terms.is_empty()
        && !asks_source(&lower)
        && !asks_page(&lower)
    {
        let lines = tx.query(CANDIDATE_LINES, &[]).await?;
        let mut matches = lines.iter().filter(|row| {
            let text = row.get::<_, &str>(1).to_ascii_lowercase();
            terms.iter().all(|term| {
                text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                    .any(|word| word == term)
            })
        });
        if let Some(row) = matches.next()
            && row.get::<_, i64>(0) == *id
            && matches.next().is_none()
        {
            return Ok(Some(row.get(1)));
        }
    } else if let TargetRef::Style(id) = target
        && !terms.is_empty()
        && !asks_source(&lower)
        && !asks_page(&lower)
    {
        let styles = crate::memory::style::list_for_agent(tx, "owner").await?;
        let mut matches = styles.iter().filter(|line| {
            let text = style_match_text(line);
            terms.iter().all(|term| {
                text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                    .any(|word| word == term)
            })
        });
        if let Some(line) = matches.next()
            && line.style_id == *id
            && matches.next().is_none()
        {
            return Ok(None);
        }
    }
    Err(ForgetError::refuse(
        "Ask which item the person wants to forget.",
        true,
    ))
}

fn unwrapped(raw: &str) -> &str {
    raw.trim_start_matches(['(', '[', '{', '"', '\'', '`'])
        .trim_end_matches([',', '.', ';', '!', '?', ')', ']', '}', '"', '\'', '`'])
}

fn as_written(raw: &str) -> Option<TargetRef> {
    TargetRef::parse(unwrapped(raw)).ok()
}

fn explicit_refs(text: &str) -> BTreeSet<TargetRef> {
    let in_korean = korean::command(text.trim().trim_end_matches(['.', '!'])).is_some();
    let mut found = BTreeSet::new();
    for raw in text.split_whitespace() {
        let token = unwrapped(raw);
        let token = if in_korean {
            korean::designated(token)
        } else {
            token
        };
        if let Ok(parsed) = TargetRef::parse(token) {
            found.insert(parsed);
        }
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Forget,
    /// "Do not remember blue orchids": it may mean the past record, future keeping, or both.
    Unclear,
    None,
}

/// Whether the words speak of what comes later rather than of what is already kept.
pub(super) fn from_now_on(lower: &str) -> bool {
    static LATER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:from now on|in (?:the )?future|going forward|again|any ?more|after this|next time|never)\b|앞으로|이제부터|지금부터|다음부터|향후|다시는|더\s*이상",
        )
        .unwrap()
    });
    LATER.is_match(lower)
}

fn request(text: &str) -> Request {
    let lower = text
        .trim()
        .trim_end_matches(['.', '!'])
        .to_ascii_lowercase();
    let lower = lower.strip_prefix("please ").unwrap_or(&lower);
    if lower.contains(['?', '\n', ';'])
        || lower.split_whitespace().any(|w| {
            matches!(
                w,
                "but" | "except" | "unless" | "if" | "or" | "without" | "instead"
            )
        })
    {
        return Request::None;
    }
    let (clear, explicit, not_kept) = if let Some(command) = korean::command(lower) {
        let explicit = !explicit_refs(lower).is_empty();
        (
            true,
            explicit,
            command.not_kept && !korean::is_previous_message(command.object),
        )
    } else {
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
            return Request::None;
        }
        let removals = [
            "take out",
            "wipe out",
            "get rid of",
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
        ];
        let object_of = |verbs: &[&str]| {
            verbs
                .iter()
                .find_map(|verb| Some(lower.strip_prefix(verb)?.strip_prefix(' ')?.to_owned()))
        };
        let kept = object_of(NOT_KEPT);
        let not_kept = kept.is_some() && !is_deictic(lower);
        let Some(object) = kept.or_else(|| object_of(&removals)) else {
            return Request::None;
        };
        let explicit = !explicit_refs(&object).is_empty();
        (is_clear(&object, explicit), explicit, not_kept)
    };
    match (clear, explicit) {
        (false, _) => Request::None,
        (true, false) if not_kept || from_now_on(lower) => Request::Unclear,
        (true, _) => Request::Forget,
    }
}

fn is_clear(object: &str, explicit: bool) -> bool {
    if !explicit {
        return !object.contains([':', ',', '.', '!'])
            && !object.trim().is_empty()
            && !object
                .split_whitespace()
                .any(|word| matches!(word, "not" | "never" | "no" | "and" | "except" | "keep"));
    }
    object.split_whitespace().all(|word| {
        let token = word.trim_end_matches(',');
        matches!(
            token,
            "and" | "its" | "all" | "history" | "versions" | "from" | "memory"
        ) || TargetRef::parse(token).is_ok()
    })
}

fn asks_history(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let lower = lower.trim().trim_end_matches(['.', '!']);
    if let Some(command) = korean::command(lower) {
        return korean::asks_history(command.object);
    }
    [
        " and its history",
        " and all its history",
        " and history",
        " and all versions",
    ]
    .iter()
    .any(|p| lower.ends_with(p))
}

fn asks_source(lower: &str) -> bool {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // Match whole words so "conversational" does not trigger the "conversation" source guard.
    ["message", "source", "turn", "conversation", "attachment"]
        .iter()
        .any(|p| {
            words
                .iter()
                .any(|w| *w == *p || w.strip_suffix('s') == Some(*p))
        })
        || lower.contains("what i said")
        || lower.contains("what i just said")
}

fn asks_page(lower: &str) -> bool {
    ["page", "file", "wiki", "document"]
        .iter()
        .any(|p| lower.contains(p))
}

fn is_deictic(lower: &str) -> bool {
    let lower = lower.strip_prefix("please ").unwrap_or(lower);
    let removals = ["forget", "delete", "remove", "erase"];
    NOT_KEPT
        .iter()
        .chain(&removals)
        .filter_map(|verb| Some((verb, lower.strip_prefix(verb)?.strip_prefix(' ')?)))
        .any(|(verb, object)| match object {
            // "Don't save this message" may be about the future only.
            "this" | "this message" => verb.ends_with(" keep") || removals.contains(verb),
            "what i just said" | "that last message" | "the last message" | "my last message"
            | "that message" => true,
            _ => false,
        })
}

fn style_match_text(line: &crate::memory::style::StyleLine) -> String {
    let body = line
        .statement
        .as_deref()
        .or_else(|| line.behavior_code.map(|c| c.fixed_sentence()))
        .unwrap_or("");
    let code = line.behavior_code.map_or("", |c| c.as_str());
    format!(
        "{body} {code} {} {} {} {}",
        line.context.fixed_phrase(),
        line.context.goal.as_str(),
        line.context.time.as_str(),
        line.context.state.as_str()
    )
    .to_ascii_lowercase()
}

fn significant_terms(lower: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for word in lower.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let w = word.trim_matches(['_', '-']);
        if !w.is_empty() && !STOPWORDS.contains(&w) && !terms.iter().any(|t| t == w) {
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
        for (text, wanted) in [
            ("Forget line:12", Request::Forget),
            ("Do not keep this.", Request::Forget),
            ("Do not remember what I just said.", Request::Forget),
            ("Don't keep this.", Request::Forget),
            ("Don't save this.", Request::Unclear),
            ("Don't save this message.", Request::Unclear),
            ("Do not store this message.", Request::Unclear),
            ("Do not keep this message.", Request::Forget),
            ("Delete this message.", Request::Forget),
            ("Stop remembering this.", Request::Unclear),
            ("Please delete page:notes and its history.", Request::Forget),
            ("Forget blue orchids.", Request::Forget),
            ("파란 난초 잊어줘", Request::Forget),
            ("방금 말한 거 기억하지 마", Request::Forget),
            ("line:12 기억하지 마", Request::Forget),
            ("Do not remember blue orchids.", Request::Unclear),
            ("Forget blue orchids from now on.", Request::Unclear),
            ("파란 난초 기억하지 마", Request::Unclear),
            ("앞으로 파란 난초 잊어줘", Request::Unclear),
            ("Show me line:12", Request::None),
            ("What did I say about bees?", Request::None),
            ("Do not forget my dentist appointment.", Request::None),
            ("Keep line:12 in memory.", Request::None),
            ("파란 난초 잊지 마", Request::None),
        ] {
            assert_eq!(request(text), wanted, "{text}");
        }
    }

    #[test]
    fn a_page_name_that_ends_like_a_particle_stays_whole() {
        for (text, page) in [
            ("Forget page:김정은", "김정은"),
            ("page:김정은 지워줘", "김정은"),
            ("page:김정은을 지워줘", "김정은"),
            ("`page:notes`를 지워줘", "notes"),
        ] {
            assert_eq!(
                explicit_refs(text),
                BTreeSet::from([TargetRef::Page(page.into())]),
                "{text}"
            );
            assert_eq!(request(text), Request::Forget, "{text}");
        }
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
