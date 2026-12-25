use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use uuid::Uuid;

use crate::crypto::domain::Domain;
use crate::memory::sources::{WebExcerpt, web_excerpts};
use crate::store::{AgentId, Store, StoreError};

use super::input::Forwarded;

#[derive(Serialize)]
pub(crate) struct Preview {
    reference: String,
    title: String,
    origin: String,
    excerpt: String,
}

static PROCESS_PREVIEW_KEY: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);

fn preview(agent: &AgentId, page: WebExcerpt) -> Option<Preview> {
    let WebExcerpt {
        id,
        origin,
        sha256,
        excerpt,
    } = page;
    let url = url::Url::parse(&origin).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let title = excerpt.lines().next()?.chars().take(80).collect();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(PROCESS_PREVIEW_KEY.as_bytes())
        .expect("valid HMAC key");
    mac.update(Domain::SourcePreview.as_bytes());
    mac.update(&[0]);
    for field in [agent.as_str(), &sha256, &origin, &excerpt] {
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
        origin,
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
            Ok(Some(
                web_excerpts(tx, agent, None)
                    .await?
                    .into_iter()
                    .filter_map(|page| preview(agent, page))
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
            Ok(web_excerpts(tx, agent, Some(id))
                .await?
                .into_iter()
                .next()
                .and_then(|page| preview(agent, page))
                .filter(|page| page.reference == reference)
                .map(|page| Forwarded {
                    from: page.origin,
                    text: page.excerpt,
                    date: None,
                }))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_made_for_another_purpose_is_not_the_one_a_page_has() {
        let page = || WebExcerpt {
            id: 7,
            origin: "https://example.com/a".to_owned(),
            sha256: "ab".to_owned(),
            excerpt: "Alpha".to_owned(),
        };
        let given = preview(&AgentId::new("muse"), page()).unwrap().reference;
        for (prefix, same) in [
            ("lina.source-preview.v1\0", true),
            ("lina.mcp-bearer.v1\0", false),
            ("", false),
        ] {
            let mut mac =
                Hmac::<sha2::Sha256>::new_from_slice(PROCESS_PREVIEW_KEY.as_bytes()).unwrap();
            mac.update(prefix.as_bytes());
            mac.update(b"muse\0ab\0https://example.com/a\0Alpha\0");
            mac.update(&7_i64.to_be_bytes());
            let made = format!("7.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));
            assert_eq!(made == given, same, "{prefix:?}");
        }
    }
}
