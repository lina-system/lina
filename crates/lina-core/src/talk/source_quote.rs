use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::permissions::redact;
use crate::store::{AgentId, Store, StoreError};

use super::input::Forwarded;

const PAGES: &str = "SELECT source_id, origin, sha256, left(body, 4096) AS body
    FROM memory.sources
    WHERE agent_id = $1 AND kind = 'web_page' AND body IS NOT NULL
      AND ($2::bigint IS NULL OR source_id = $2)
    ORDER BY source_id DESC LIMIT 12";

#[derive(Serialize)]
pub(crate) struct Preview {
    reference: String,
    title: String,
    origin: String,
    excerpt: String,
}

static PROCESS_PREVIEW_KEY: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);

fn preview(agent: &AgentId, row: Row) -> Option<Preview> {
    let id: i64 = row.get("source_id");
    let origin: &str = row.get("origin");
    let url = url::Url::parse(origin).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let body = redact::stored(row.get("body"));
    let excerpt: String = body.trim().chars().take(600).collect();
    let title = excerpt.lines().next()?.chars().take(80).collect();
    let mut mac = Hmac::<sha2_0_11::Sha256>::new_from_slice(PROCESS_PREVIEW_KEY.as_bytes())
        .expect("valid HMAC key");
    for field in [agent.as_str(), row.get("sha256"), origin, &excerpt] {
        mac.update(field.as_bytes());
        mac.update(&[0]);
    }
    mac.update(&id.to_be_bytes());
    Some(Preview {
        reference: format!(
            "{id}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        ),
        title,
        origin: redact::stored(origin),
        excerpt,
    })
}

pub(crate) async fn list(
    store: &Store,
    agent: &AgentId,
) -> Result<Option<Vec<Preview>>, StoreError> {
    store
        .scoped(agent, async |tx| {
            if super::agent(tx, agent).await?.is_none() {
                return Ok(None);
            }
            let rows = tx.query(PAGES, &[&agent.as_str(), &None::<i64>]).await?;
            Ok(Some(
                rows.into_iter()
                    .filter_map(|row| preview(agent, row))
                    .collect(),
            ))
        })
        .await
}

pub(crate) async fn resolve(
    store: &Store,
    agent: &AgentId,
    reference: &str,
) -> Result<Option<Forwarded>, StoreError> {
    let Some(id) = reference
        .split_once('.')
        .and_then(|(id, _)| id.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    store
        .scoped(agent, async |tx| {
            Ok(tx
                .query_opt(PAGES, &[&agent.as_str(), &id])
                .await?
                .and_then(|row| preview(agent, row))
                .filter(|page| page.reference == reference)
                .map(|page| Forwarded {
                    from: page.origin,
                    text: page.excerpt,
                    date: None,
                }))
        })
        .await
}
