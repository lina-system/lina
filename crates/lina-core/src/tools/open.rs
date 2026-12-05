//! open: the text behind a search hit's reference, in pages of at most [`PAGE_CHARS`] characters. A position counts
//! characters of the text, and a message never changes, so the pages join to the whole text. A summary's text is
//! rendered by the store from what is under it, and a brain page's from its compiled truth and its lines, so a page is
//! one `substr` of it too. Opening a person's shared page names the caller's own page about the same person when it
//! exists, and opening the caller's own page names the shared one. A goal, a to-do and a decision are the text search
//! indexes, and every agent may open every one of them. The agent's rights read a message, a summary or a brain row,
//! so another agent's private row is not readable, and a line lists only the sources the agent may open.
//! A message or a line from outside gives its page of text inside the quoted block ([`crate::quoted`]) under
//! 'external', never as 'text', and a brain page lists such a line without its text. A line that was replaced or ended
//! still opens, with its state and its successor, and a brain page lists it by its state in place of its text.
//! A `goal:` ref may carry a title instead of an id: one goal of that title opens as its id would, and several answer
//! with their refs. A `file:<run>/<name>` ref is a file a proven or accepted run of a goal of the agent's own handed in,
//! by the name its result gives; its text is paged like a message's, and no other agent may open it.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::artifacts;
use crate::forge::Git;
use crate::quoted::{self, Quoted};
use crate::store::{AgentId, Store, StoreError};
use crate::turn::stored;
use crate::work::{self, RunId};

/// A quarter of the default result budget: JSON escaping can double a text, and a round may open a few.
const PAGE_CHARS: i32 = 25_000;

const MESSAGE: &str = "SELECT role, to_char(coalesce(ts, observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        coalesce(grade, 'external'), substr(coalesce(content, ''), $2 + 1, $3) AS text,
        length(coalesce(content, '')) AS length,
        concat(coalesce(author, speaker_ref, speaker),
               CASE WHEN source = 'messages' THEN ' in ' || conversation_id END) AS origin
    FROM memory.messages WHERE uid = $1 AND forgotten_at IS NULL";

/// A leaf's text is the messages under it, each behind its ref and role, with the calls it made; a node's is the
/// summaries one depth down inside its range, each behind its ref. Oldest first, a blank line between.
const SUMMARY: &str = "SELECT s.depth, to_char(s.made_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), s.grade,
        substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM memory.summaries AS s, LATERAL (SELECT coalesce(CASE WHEN s.depth = 0 THEN
            (SELECT string_agg('[msg:' || m.uid || '] ' || coalesce(m.role, '') || E'\\n' || coalesce(m.content, '')
                    || coalesce((SELECT string_agg(E'\\ncall ' || (c.call -> 'function' ->> 'name') || ' '
                                                   || (c.call -> 'function' ->> 'arguments'), '')
                                 FROM jsonb_array_elements(m.tool_calls) AS c (call)), ''),
                    E'\\n\\n' ORDER BY t.seq, m.message_id)
             FROM memory.turns AS t JOIN memory.messages AS m ON m.turn_id = t.turn_id
             WHERE t.conversation_id = s.conversation_id AND t.seq BETWEEN s.from_turn AND s.to_turn
                 AND m.forgotten_at IS NULL)
        ELSE
            (SELECT string_agg('[sum:' || d.summary_id || E']\\n' || d.text, E'\\n\\n' ORDER BY d.from_turn)
             FROM memory.summaries AS d
             WHERE d.conversation_id = s.conversation_id AND d.depth = s.depth - 1
                 AND d.from_turn >= s.from_turn AND d.to_turn <= s.to_turn)
        END, '') AS text) AS body
    WHERE s.summary_id = $1";

/// A line with its page's ref, the refs of its sources, and its state: when replaced, its successor and that
/// successor's text; when ended, when and why; when contested, with which line.
const LINE: &str = "SELECT l.at::text, l.grade, 'page:' || l.page_slug, substr(l.text, $2 + 1, $3) AS text,
        length(l.text) AS length,
        ARRAY(SELECT 'msg:' || m.uid FROM brain.line_sources AS s JOIN memory.messages AS m USING (message_id)
              WHERE s.line_id = l.line_id AND m.forgotten_at IS NULL ORDER BY m.message_id),
        coalesce('line of page:' || l.page_slug, 'line about ' || l.who) AS origin,
        l.state, l.replaced_by, successor.grade AS successor_grade, left(successor.text, $3) AS successor_text,
        to_char(l.ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS ended_at, l.end_reason,
        l.contested_with
    FROM brain.lines AS l LEFT JOIN brain.lines AS successor ON successor.line_id = l.replaced_by
    WHERE l.line_id = $1";

/// A page's text is its compiled truth, then each of its lines behind its ref, date and grade, oldest first. A line
/// from outside shows no text: its own ref opens it inside the quoted block. A replaced or ended line shows its state
/// in place of its text, and a contested one names its partner before its text.
/// `other` is the caller's own page about the same person, or the shared one, when that page exists.
const PAGE: &str = "SELECT p.title, substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length,
        p.agent_id = '*' AS is_shared,
        (SELECT 'page:' || other.slug FROM brain.pages AS other
         WHERE p.person IS NOT NULL AND other.person = p.person
             AND other.agent_id = CASE WHEN p.agent_id = '*' THEN public.lina_current_agent() ELSE '*' END) AS other
    FROM brain.pages AS p, LATERAL (SELECT concat_ws(E'\\n\\n', nullif(p.compiled_truth, ''),
            (SELECT string_agg('[line:' || l.line_id || '] ' || l.at || ' ' || l.grade
                                   || CASE l.state
                                          WHEN 'replaced' THEN ' replaced' || coalesce(' by line:' || l.replaced_by, '')
                                          WHEN 'ended' THEN ' ended ' || to_char(l.ended_at AT TIME ZONE 'UTC', 'YYYY-MM-DD')
                                                            || ' ' || l.end_reason
                                          ELSE CASE WHEN l.state = 'contested' THEN ' contested with line:' || l.contested_with
                                                    ELSE '' END
                                               || CASE WHEN l.grade = 'external' THEN '' ELSE ' ' || l.text END
                                      END, E'\\n'
                               ORDER BY l.at, l.line_id)
             FROM brain.lines AS l WHERE l.page_slug = p.slug)) AS text) AS body
    WHERE p.slug = $1";

/// The text search indexes, paged like a message. Date is UTC, as a message's is.
const GOAL: &str = "SELECT to_char(g.changed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        'agent', substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM work.goals AS g, LATERAL (SELECT concat_ws(' ', g.title, g.direction, nullif(g.line, '')) AS text) AS body
    WHERE g.goal_id = $1";

const TODO: &str = "SELECT to_char(t.state_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
        substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM work.todos AS t, LATERAL (SELECT concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
        nullif(t.note, ''), nullif(t.answer, '')) AS text) AS body
    WHERE t.todo_id = $1";

const DECISION: &str = "SELECT to_char(d.at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
        substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM work.decisions AS d, LATERAL (SELECT coalesce(d.sentence, d.data::text) AS text) AS body
    WHERE d.decision_id = $1";

/// The goals of this exact title, oldest first.
const TITLED: &str = "SELECT goal_id FROM work.goals WHERE title = $1 ORDER BY created_at, goal_id";

/// The prefixes a caller can pass. The description, the parameter and the refusal name the same list.
const REFS: &str =
    "msg:..., sum:..., line:..., page:..., goal:..., todo:..., decision:... or file:<run>/<name>";

/// What a ref names.
#[derive(Clone, Copy)]
enum Target<'a> {
    Message(&'a str),
    Summary(i64),
    Line(i64),
    Page(&'a str),
    Goal(Uuid),
    /// A goal named by its title, not yet resolved to an id.
    Title(&'a str),
    Todo(Uuid),
    Decision(i64),
    /// A file of a run: its id and the name its result gives.
    File(Uuid, &'a str),
}

impl<'a> Target<'a> {
    fn parse(reference: &'a str) -> Option<Self> {
        if let Some(uid) = reference.strip_prefix("msg:") {
            return Some(Self::Message(uid));
        }
        if let Some(slug) = reference.strip_prefix("page:") {
            return Some(Self::Page(slug));
        }
        if let Some(id) = reference.strip_prefix("line:") {
            return id.parse().ok().map(Self::Line);
        }
        if let Some(id) = reference.strip_prefix("goal:") {
            let id = id.trim();
            return Some(Uuid::parse_str(id).map_or(Self::Title(id), Self::Goal));
        }
        if let Some(id) = reference.strip_prefix("todo:") {
            return Uuid::parse_str(id).ok().map(Self::Todo);
        }
        if let Some(id) = reference.strip_prefix("decision:") {
            return id.parse().ok().map(Self::Decision);
        }
        if let Some(file) = reference.strip_prefix("file:") {
            let (run, name) = file.split_once('/')?;
            return Some(Self::File(Uuid::parse_str(run).ok()?, name));
        }
        reference
            .strip_prefix("sum:")?
            .parse()
            .ok()
            .map(Self::Summary)
    }
}

/// Where a run's files are read from (crate::artifacts::read).
#[derive(Clone)]
struct Disk {
    home: PathBuf,
    forge: Option<Arc<Git>>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let disk = Disk {
        home: needs.services.home.clone(),
        forge: needs.services.forge.clone(),
    };
    tools.register(
        "open",
        entry(needs.turn.agent.clone(), needs.services.store.clone(), disk),
    );
}

fn entry(agent: AgentId, store: Store, disk: Disk) -> Entry {
    Entry {
        description: format!(
            "Open the whole text behind the ref of a search hit ({REFS}), at most {PAGE_CHARS} characters per call. \
             A sum: ref is a summary of older turns: it opens to the messages it stands for, or to the summaries \
             under it, each behind its own ref. A line: ref is a line of a brain page: it gives its page's ref and \
             the msg: refs of its sources. A page: ref is a brain page: it opens to its text, then its lines, each \
             behind its own ref; a replaced or ended line shows its state in place of its text. A goal, to-do or \
             decision ref is a row of the work record, and every agent may open every one of them. Its text is the \
             text search indexes. A decision's grade says who made it: \
             owner the person, agent the agent's assumption, default the default. A goal ref may carry the goal's \
             title instead of its id: one goal of that title opens, several answer with their refs. A \
             file:<run id>/<name> ref is a file a proven run of a goal of yours handed in, by the name its result \
             gives; its text comes in pages like a message, and only the goal's own agent may open it. When 'next' \
             is a number, call again with at=next for the rest. A person's shared page and your own page about the \
             same person are two pages, and opening one names the other when it exists."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "ref": {"type": "string", "description": format!("The ref of a search hit: {REFS}")},
                "at": {"type": "integer", "minimum": 0, "description": "The character position to start at (default 0); pass the 'next' of the page before."}
            },
            "required": ["ref"]
        }),
        step: Step::Memory,
        preview: Box::new(|args| args["ref"].as_str().unwrap_or_default().to_owned()),
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: false,
        }),
        budget: None,
        ask: Box::new(|_| None),
        body: Box::new(move |args, _, _, _| {
            let (agent, store, disk) = (agent.clone(), store.clone(), disk.clone());
            Box::pin(async move { open(&store, &agent, &disk, &args).await })
        }),
    }
}

async fn open(store: &Store, agent: &AgentId, disk: &Disk, args: &Value) -> Value {
    let reference = args["ref"].as_str().unwrap_or_default().trim();
    let Some(target) = Target::parse(reference) else {
        return json!({"error": format!("{reference:?} is not a reference open knows; pass the ref of a search hit ({REFS}).")});
    };
    let Ok(at) = i32::try_from(args["at"].as_i64().unwrap_or(0)) else {
        return json!({"error": "at must be a character position, 0 or more."});
    };
    if at < 0 {
        return json!({"error": "at must be a character position, 0 or more."});
    }
    if let Target::File(run, name) = target {
        return file(store, agent, disk, reference, (run, name), at).await;
    }
    let (target, resolved) = match titled(store, agent, reference, target).await {
        Ok(found) => found,
        Err(answer) => return answer,
    };
    let reference = resolved.as_deref().unwrap_or(reference);
    let row = store
        .scoped(agent, async |transaction| {
            Ok(match target {
                Target::Message(uid) => {
                    transaction
                        .query_opt(MESSAGE, &[&uid, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Summary(id) => {
                    transaction
                        .query_opt(SUMMARY, &[&id, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Line(id) => {
                    transaction
                        .query_opt(LINE, &[&id, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Page(slug) => {
                    transaction
                        .query_opt(PAGE, &[&slug, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Goal(id) => {
                    transaction
                        .query_opt(GOAL, &[&id, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Todo(id) => {
                    transaction
                        .query_opt(TODO, &[&id, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Decision(id) => {
                    transaction
                        .query_opt(DECISION, &[&id, &at, &PAGE_CHARS])
                        .await?
                }
                Target::Title(_) | Target::File(..) => unreachable!("resolved or answered above"),
            })
        })
        .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return json!({"error": format!("{reference} is not readable.")}),
        Err(error) => return json!({"error": stored(error)}),
    };
    let text: String = row.get("text");
    let end = at + text.chars().count() as i32;
    let next = (end < row.get::<_, i32>("length")).then_some(end);
    let mut answer = match target {
        Target::Message(_) => json!({
            "ref": reference,
            "kind": "msg",
            "role": row.get::<_, Option<String>>(0),
            "date": row.get::<_, String>(1),
            "grade": row.get::<_, String>(2),
            "text": text,
            "next": next,
        }),
        Target::Summary(_) => json!({
            "ref": reference,
            "kind": "sum",
            "depth": row.get::<_, i32>(0),
            "date": row.get::<_, String>(1),
            "grade": row.get::<_, String>(2),
            "text": text,
            "next": next,
        }),
        Target::Line(_) => line_open(reference, &row, &text, next),
        Target::Page(_) => page_open(reference, &row, &text, next),
        Target::Goal(_) => work_page(reference, "goal", &row, &text, next),
        Target::Title(_) | Target::File(..) => unreachable!("resolved or answered above"),
        Target::Todo(_) => work_page(reference, "todo", &row, &text, next),
        Target::Decision(_) => work_page(reference, "decision", &row, &text, next),
    };
    let (kind, grade) = (answer["kind"].as_str(), answer["grade"].as_str());
    if quoted::external(kind.unwrap_or_default(), grade.unwrap_or_default()) {
        let item = Quoted {
            source: reference,
            date: answer["date"].as_str().unwrap_or_default(),
            origin: row.get("origin"),
            text: &text,
        };
        let block = quoted::block(&[item]);
        let fields = answer.as_object_mut().expect("an answer is an object");
        fields.remove("text");
        fields.insert("external".to_owned(), json!(block));
    }
    answer
}

/// The goal a title names, as the ref that opens it; every other target as it is. Several goals of one title answer with
/// their refs, and none is not readable, as a missing row is.
async fn titled<'a>(
    store: &Store,
    agent: &AgentId,
    reference: &str,
    target: Target<'a>,
) -> Result<(Target<'a>, Option<String>), Value> {
    let Target::Title(title) = target else {
        return Ok((target, None));
    };
    let goals = store
        .scoped(agent, async |transaction| {
            let rows = transaction.query(TITLED, &[&title]).await?;
            Ok::<_, StoreError>(
                rows.iter()
                    .map(|row| row.get::<_, Uuid>(0))
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .map_err(|error| json!({"error": stored(error)}))?;
    match goals.as_slice() {
        [] => Err(json!({"error": format!("{reference} is not readable.")})),
        [id] => Ok((Target::Goal(*id), Some(format!("goal:{id}")))),
        _ => Err(json!({
            "ref": reference,
            "goals": goals.iter().map(|id| format!("goal:{id}")).collect::<Vec<_>>(),
        })),
    }
}

/// One page of a run's file. The row says whether the agent may read it; the bytes are read outside the transaction,
/// as a forge read may be slow.
async fn file(
    store: &Store,
    agent: &AgentId,
    disk: &Disk,
    reference: &str,
    (run, name): (Uuid, &str),
    at: i32,
) -> Value {
    let run = RunId(run);
    let kept = store
        .scoped(agent, async |transaction| {
            work::artifact_kept(transaction, agent, run, name).await
        })
        .await;
    let artifact = match kept {
        Ok(Some(artifact)) => artifact,
        Ok(None) => return json!({"error": format!("{reference} is not readable.")}),
        Err(error) => return json!({"error": stored(error)}),
    };
    if artifact.large {
        return json!({"error": format!(
            "{reference} is {} bytes, kept in the large-file store; open reads files up to 8 MiB. It is on the Desk.",
            artifact.bytes
        )});
    }
    let forge = disk.forge.as_deref();
    let bytes = match artifacts::read_settled(store, &disk.home, forge, run, name, &artifact).await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(unread)) => return json!({"error": format!("{reference} cannot be read: {unread}")}),
        Err(error) => return json!({"error": stored(error)}),
    };
    let Ok(whole) = String::from_utf8(bytes) else {
        return json!({"error": format!("{reference} is not text.")});
    };
    let text: String = whole
        .chars()
        .skip(at as usize)
        .take(PAGE_CHARS as usize)
        .collect();
    let end = at as usize + text.chars().count();
    let next = (end < whole.chars().count()).then_some(end);
    json!({
        "ref": reference,
        "kind": "file",
        "goal": format!("goal:{}", artifact.goal),
        "bytes": artifact.bytes,
        "text": text,
        "next": next,
    })
}

/// A line with its state: a replaced one names its successor and gives the successor's text unless it came from
/// outside, whose own ref opens it inside the quoted block.
fn line_open(reference: &str, row: &tokio_postgres::Row, text: &str, next: Option<i32>) -> Value {
    let state: String = row.get("state");
    let mut line = json!({
        "ref": reference,
        "kind": "line",
        "date": row.get::<_, String>(0),
        "grade": row.get::<_, String>(1),
        "page": row.get::<_, Option<String>>(2),
        "state": state,
        "text": text,
        "next": next,
        "sources": row.get::<_, Vec<String>>(5),
    });
    match state.as_str() {
        "replaced" => {
            if let Some(successor) = row.get::<_, Option<i64>>("replaced_by") {
                line["replaced_by"] = json!(format!("line:{successor}"));
                if row.get::<_, Option<String>>("successor_grade").as_deref() != Some("external") {
                    line["now"] = json!(row.get::<_, Option<String>>("successor_text"));
                }
            }
        }
        "ended" => {
            line["ended_at"] = json!(row.get::<_, Option<String>>("ended_at"));
            line["end_reason"] = json!(row.get::<_, Option<String>>("end_reason"));
        }
        "contested" => {
            line["contested_with"] = json!(format!("line:{}", row.get::<_, i64>("contested_with")));
        }
        _ => {}
    }
    line
}

fn page_open(reference: &str, row: &tokio_postgres::Row, text: &str, next: Option<i32>) -> Value {
    let mut page = json!({
        "ref": reference,
        "kind": "page",
        "title": row.get::<_, String>(0),
        "text": text,
        "next": next,
    });
    if let Some(other) = row.get::<_, Option<String>>("other") {
        let key = if row.get::<_, bool>("is_shared") {
            "own"
        } else {
            "shared"
        };
        page[key] = json!(other);
    }
    page
}

fn work_page(
    reference: &str,
    kind: &str,
    row: &tokio_postgres::Row,
    text: &str,
    next: Option<i32>,
) -> Value {
    json!({
        "ref": reference,
        "kind": kind,
        "date": row.get::<_, String>(0),
        "grade": row.get::<_, String>(1),
        "text": text,
        "next": next,
    })
}
