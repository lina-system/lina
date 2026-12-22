//! A picture the owner sent, given back by its place in the message: the data URL its row keeps in `native.parts`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use tokio_postgres::types::Json;

use crate::model::Part;
use crate::store::{AgentId, Store, StoreError};

const PARTS: &str = "SELECT m.native -> 'parts',
        CASE WHEN m.native ->> 'edit_version' ~ '^[0-9]+$'
            THEN (m.native ->> 'edit_version')::bigint END,
        coalesce(t.state = 'queued', false)
    FROM talk.messages AS m
    LEFT JOIN talk.turns AS t ON t.turn_id = m.turn_id
    WHERE m.agent_id = $1 AND m.uid = $2 AND m.native ? 'parts'";

/// Picture types a browser shows as a picture and cannot run. Any other type, scripted SVG among them, is given as
/// opaque bytes so a picture opened on its own address never runs in the app's origin.
const SHOWN: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
];
pub const OPAQUE: &str = "application/octet-stream";

pub struct Picture {
    pub media: &'static str,
    pub bytes: Vec<u8>,
    pub edit_version: Option<i64>,
    pub queued: bool,
}

/// The `position`-th picture, counting from 0, of the message `uid` of the agent: None when the agent has no such
/// message or the message has no such picture.
pub async fn of(
    store: &Store,
    agent: &AgentId,
    uid: &str,
    position: usize,
) -> Result<Option<Picture>, StoreError> {
    let row = store
        .scoped(agent, async |tx| {
            Ok(tx
                .query_opt(PARTS, &[&agent.as_str(), &uid])
                .await?
                .map(|row| {
                    (
                        row.get::<_, Json<Value>>(0).0,
                        row.get::<_, Option<i64>>(1),
                        row.get::<_, bool>(2),
                    )
                }))
        })
        .await?;
    let Some((parts_json, edit_version, queued)) = row else {
        return Ok(None);
    };
    let Ok(parts) = serde_json::from_value::<Vec<Part>>(parts_json) else {
        return Ok(None);
    };
    let url = parts
        .into_iter()
        .filter_map(|part| match part {
            Part::ImageUrl { image_url } => Some(image_url.url),
            Part::Text { .. } => None,
        })
        .nth(position);
    Ok(url
        .as_deref()
        .and_then(|url| decode(url, edit_version, queued)))
}

/// A data URL the core checked when it took the message: `data:image/<type>;base64,<data>`.
fn decode(url: &str, edit_version: Option<i64>, queued: bool) -> Option<Picture> {
    let (kind, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    let media = SHOWN
        .iter()
        .find(|shown| shown.eq_ignore_ascii_case(kind))
        .copied()
        .unwrap_or(OPAQUE);
    Some(Picture {
        media,
        bytes: STANDARD.decode(data).ok()?,
        edit_version,
        queued,
    })
}
