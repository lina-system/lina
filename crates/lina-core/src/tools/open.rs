//! open: the text behind a search hit's reference, in pages of at most [`PAGE_CHARS`] characters. A position counts
//! characters of the text, and a message never changes, so the pages join to the whole text. The agent's rights read
//! the row, so another agent's private row is not readable.

use serde_json::{Value, json};

use super::{Entry, Needs, Sharing, Tools};
use crate::store::{AgentId, Store};
use crate::turn::stored;

/// A quarter of the default result budget: JSON escaping can double a text, and a round may open a few.
const PAGE_CHARS: i32 = 25_000;

const MESSAGE: &str = "SELECT role, to_char(coalesce(ts, observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        coalesce(grade, 'external'), substr(coalesce(content, ''), $2 + 1, $3), length(coalesce(content, ''))
    FROM memory.messages WHERE uid = $1 AND forgotten_at IS NULL";

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.register(
        "open",
        entry(needs.turn.agent.clone(), needs.services.store.clone()),
    );
}

fn entry(agent: AgentId, store: Store) -> Entry {
    Entry {
        description: format!(
            "Open the whole text behind the ref of a search hit (msg:...), at most {PAGE_CHARS} characters per call. \
             When 'next' is a number, call again with at=next for the rest."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "ref": {"type": "string", "description": "The ref of a search hit."},
                "at": {"type": "integer", "minimum": 0, "description": "The character position to start at (default 0); pass the 'next' of the page before."}
            },
            "required": ["ref"]
        }),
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
    let Some(uid) = reference.strip_prefix("msg:") else {
        return json!({"error": format!("{reference:?} is not a reference open knows; pass the ref of a search hit (msg:...).")});
    };
    let Ok(at) = i32::try_from(args["at"].as_i64().unwrap_or(0)) else {
        return json!({"error": "at must be a character position, 0 or more."});
    };
    if at < 0 {
        return json!({"error": "at must be a character position, 0 or more."});
    }
    let row = store
        .scoped(agent, async |transaction| {
            Ok(transaction
                .query_opt(MESSAGE, &[&uid, &at, &PAGE_CHARS])
                .await?)
        })
        .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return json!({"error": format!("{reference} is not readable.")}),
        Err(error) => return json!({"error": stored(error)}),
    };
    let text: String = row.get(3);
    let end = at + text.chars().count() as i32;
    json!({
        "ref": reference,
        "kind": "msg",
        "role": row.get::<_, Option<String>>(0),
        "date": row.get::<_, String>(1),
        "grade": row.get::<_, String>(2),
        "text": text,
        "next": (end < row.get::<_, i32>(4)).then_some(end),
    })
}
