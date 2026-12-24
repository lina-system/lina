use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{CONVERSATION, Entry, History, entries};
use crate::permissions::redact::stored;
use crate::store::{AgentId, Store, StoreError};
use crate::world;

const LIMIT: usize = 50;

#[derive(Serialize)]
pub(crate) struct Hit {
    agent: String,
    session_id: Uuid,
    id: String,
    timestamp: f64,
    preview: String,
}

impl History {
    pub(crate) fn for_client(mut self) -> Self {
        for entry in &mut self.messages {
            entry.redact_stored_fields();
        }
        for entry in self.references.values_mut() {
            entry.redact_stored_fields();
        }
        for draft in self.reply.iter_mut().flatten() {
            draft.content = stored(&draft.content);
        }
        self
    }
}

impl Entry {
    fn redact_stored_fields(&mut self) {
        self.content = stored(&self.content);
        if let Some(text) = &mut self.text {
            *text = stored(text);
        }
        if let Some(Value::Array(pieces)) = &mut self.forwarded {
            for piece in pieces {
                for key in ["from", "text", "date"] {
                    if let Some(Value::String(text)) = piece.get_mut(key) {
                        *text = stored(text);
                    }
                }
            }
        }
    }

    fn preview(&self, query: &Regex) -> Option<String> {
        if self.answers.is_some() {
            return None;
        }
        match self.role.as_str() {
            "assistant" if self.pointer.is_none() => excerpt(&self.content, query),
            "user" => {
                if let Some(pieces) = &self.forwarded {
                    return pieces
                        .as_array()?
                        .iter()
                        .find_map(|part| excerpt(part["text"].as_str()?, query));
                }
                let text = self.text.as_deref().unwrap_or_else(|| {
                    if self.content.starts_with("[LINA app]") {
                        self.content.split_once('\n').map_or("", |(_, body)| body)
                    } else {
                        &self.content
                    }
                });
                excerpt(text, query)
            }
            _ => None,
        }
    }
}

fn excerpt(text: &str, query: &Regex) -> Option<String> {
    let hit = query.find(text)?;
    let start = text[..hit.start()]
        .char_indices()
        .rev()
        .nth(31)
        .map_or(0, |(i, _)| i);
    let end = text[hit.end()..]
        .char_indices()
        .nth(64)
        .map_or(text.len(), |(i, _)| hit.end() + i);
    Some(text[start..end].to_owned())
}

pub(crate) async fn search(store: &Store, query: &Regex) -> Result<Vec<Hit>, StoreError> {
    let agents = store
        .shared(async |tx| world::read::agents(tx).await)
        .await?;
    let mut matches = Vec::new();
    for agent in agents {
        let id = AgentId::new(&agent.id);
        let chat = store
            .scoped(&id, async |tx| {
                if crate::talk::agent(tx, &id).await?.is_none() {
                    return Ok(None);
                }
                let Some(row) = tx.query_opt(CONVERSATION, &[&id.as_str()]).await? else {
                    return Ok(None);
                };
                let session: Uuid = row.get(0);
                let messages = entries(tx, &id, Some(&session.to_string())).await?;
                Ok(Some((session, messages)))
            })
            .await?;
        let Some((session_id, messages)) = chat else {
            continue;
        };
        for mut entry in messages {
            entry.redact_stored_fields();
            if let Some(preview) = entry.preview(query) {
                matches.push(Hit {
                    agent: agent.id.clone(),
                    session_id,
                    id: entry.id,
                    timestamp: entry.timestamp,
                    preview,
                });
            }
        }
        matches.sort_by(|a, b| {
            b.timestamp
                .total_cmp(&a.timestamp)
                .then_with(|| a.id.cmp(&b.id))
        });
        matches.truncate(LIMIT);
    }
    Ok(matches)
}
