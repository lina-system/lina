//! open: the text behind a search hit's reference, in pages of at most [`PAGE_CHARS`] characters. A position counts
//! characters of the text, and a message never changes, so the pages join to the whole text. A summary's text is
//! rendered by the store from what is under it, and a brain page's from its compiled truth and its lines, so a page is
//! one `substr` of it too. Opening a person's shared page names the caller's own page about the same person when it
//! exists, and opening the caller's own page names the shared one. A goal, a to-do and a decision are the text search
//! indexes, and every agent may open every one of them. The agent's rights read a message, a summary or a brain row,
//! so another agent's private row is not readable, and a line lists only the sources the agent may open.
//! A message or a line from outside gives its page of text inside the quoted block ([`crate::quoted`]) under
//! 'external', never as 'text', and a brain page lists such a line without its text.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::quoted::{self, Quoted};
use crate::store::{AgentId, Store};
use crate::turn::stored;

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

/// A line with its page's ref and the refs of its sources.
const LINE: &str = "SELECT l.at::text, l.grade, 'page:' || l.page_slug, substr(l.text, $2 + 1, $3) AS text,
        length(l.text) AS length,
        ARRAY(SELECT 'msg:' || m.uid FROM brain.line_sources AS s JOIN memory.messages AS m USING (message_id)
              WHERE s.line_id = l.line_id AND m.forgotten_at IS NULL ORDER BY m.message_id),
        coalesce('line of page:' || l.page_slug, 'line about ' || l.who) AS origin
    FROM brain.lines AS l WHERE l.line_id = $1";

/// A page's text is its compiled truth, then each of its lines behind its ref, date and grade, oldest first. A line
/// from outside shows no text: its own ref opens it inside the quoted block.
/// `other` is the caller's own page about the same person, or the shared one, when that page exists.
const PAGE: &str = "SELECT p.title, substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length,
        p.agent_id = '*' AS is_shared,
        (SELECT 'page:' || other.slug FROM brain.pages AS other
         WHERE p.person IS NOT NULL AND other.person = p.person
             AND other.agent_id = CASE WHEN p.agent_id = '*' THEN public.lina_current_agent() ELSE '*' END) AS other
    FROM brain.pages AS p, LATERAL (SELECT concat_ws(E'\\n\\n', nullif(p.compiled_truth, ''),
            (SELECT string_agg('[line:' || l.line_id || '] ' || l.at || ' ' || l.grade
                                   || CASE WHEN l.grade = 'external' THEN '' ELSE ' ' || l.text END, E'\\n'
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

/// The prefixes a caller can pass. The description, the parameter and the refusal name the same list.
const REFS: &str = "msg:..., sum:..., line:..., page:..., goal:..., todo:... or decision:...";

/// What a ref names.
#[derive(Clone, Copy)]
enum Target<'a> {
    Message(&'a str),
    Summary(i64),
    Line(i64),
    Page(&'a str),
    Goal(Uuid),
    Todo(Uuid),
    Decision(i64),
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
            return Uuid::parse_str(id).ok().map(Self::Goal);
        }
        if let Some(id) = reference.strip_prefix("todo:") {
            return Uuid::parse_str(id).ok().map(Self::Todo);
        }
        if let Some(id) = reference.strip_prefix("decision:") {
            return id.parse().ok().map(Self::Decision);
        }
        reference
            .strip_prefix("sum:")?
            .parse()
            .ok()
            .map(Self::Summary)
    }
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.register(
        "open",
        entry(needs.turn.agent.clone(), needs.services.store.clone()),
    );
}

fn entry(agent: AgentId, store: Store) -> Entry {
    Entry {
        description: format!(
            "Open the whole text behind the ref of a search hit ({REFS}), at most {PAGE_CHARS} characters per call. \
             A sum: ref is a summary of older turns: it opens to the messages it stands for, or to the summaries \
             under it, each behind its own ref. A line: ref is a line of a brain page: it gives its page's ref and \
             the msg: refs of its sources. A page: ref is a brain page: it opens to its text, then its lines, each \
             behind its own ref. A goal, to-do or decision ref is a row of the work record, and every agent may open \
             every one of them. Its text is the text search indexes. A decision's grade says who made it: \
             owner the person, agent the agent's assumption, default the default. When 'next' is a number, call \
             again with at=next for the rest. A person's shared page and your own page about the same person are \
             two pages, and opening one names the other when it exists."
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
            let (agent, store) = (agent.clone(), store.clone());
            Box::pin(async move { open(&store, &agent, &args).await })
        }),
    }
}

async fn open(store: &Store, agent: &AgentId, args: &Value) -> Value {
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
        Target::Line(_) => json!({
            "ref": reference,
            "kind": "line",
            "date": row.get::<_, String>(0),
            "grade": row.get::<_, String>(1),
            "page": row.get::<_, Option<String>>(2),
            "text": text,
            "next": next,
            "sources": row.get::<_, Vec<String>>(5),
        }),
        Target::Page(_) => page_open(reference, &row, &text, next),
        Target::Goal(_) => work_page(reference, "goal", &row, &text, next),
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
