//! open: the text behind a search hit's reference, in pages of at most [`PAGE_CHARS`] characters. A position counts
//! characters of the text, and a message never changes, so the pages join to the whole text. A summary's text is
//! rendered by the store from what is under it, and a brain page's from its compiled truth and its lines, so a page is
//! one `substr` of it too. The agent's rights read the row, so another agent's private row is not readable, and a
//! line lists only the sources the agent may open.

use serde_json::{Value, json};

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::store::{AgentId, Store};
use crate::turn::stored;

/// A quarter of the default result budget: JSON escaping can double a text, and a round may open a few.
const PAGE_CHARS: i32 = 25_000;

const MESSAGE: &str = "SELECT role, to_char(coalesce(ts, observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        coalesce(grade, 'external'), substr(coalesce(content, ''), $2 + 1, $3) AS text,
        length(coalesce(content, '')) AS length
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
              WHERE s.line_id = l.line_id AND m.forgotten_at IS NULL ORDER BY m.message_id)
    FROM brain.lines AS l WHERE l.line_id = $1";

/// A page's text is its compiled truth, then each of its lines behind its ref, date and grade, oldest first.
const PAGE: &str = "SELECT p.title, substr(body.text, $2 + 1, $3) AS text, length(body.text) AS length
    FROM brain.pages AS p, LATERAL (SELECT concat_ws(E'\\n\\n', nullif(p.compiled_truth, ''),
            (SELECT string_agg('[line:' || l.line_id || '] ' || l.at || ' ' || l.grade || ' ' || l.text, E'\\n'
                               ORDER BY l.at, l.line_id)
             FROM brain.lines AS l WHERE l.page_slug = p.slug)) AS text) AS body
    WHERE p.slug = $1";

/// What a ref names.
#[derive(Clone, Copy)]
enum Target<'a> {
    Message(&'a str),
    Summary(i64),
    Line(i64),
    Page(&'a str),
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
            "Open the whole text behind the ref of a search hit (msg:..., sum:..., line:... or page:...), at most \
             {PAGE_CHARS} characters per call. A sum: ref is a summary of older turns: it opens to the messages it \
             stands for, or to the summaries under it, each behind its own ref. A line: ref is a line of a brain page: \
             it gives its page's ref and the msg: refs of its sources. A page: ref is a brain page: it opens to its \
             text, then its lines, each behind its own ref. When 'next' is a number, call again with at=next for the \
             rest."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "ref": {"type": "string", "description": "The ref of a search hit: msg:..., sum:..., line:... or page:..."},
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
        return json!({"error": format!("{reference:?} is not a reference open knows; pass the ref of a search hit (msg:..., sum:..., line:... or page:...).")});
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
    match target {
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
        Target::Page(_) => json!({
            "ref": reference,
            "kind": "page",
            "title": row.get::<_, String>(0),
            "text": text,
            "next": next,
        }),
    }
}
