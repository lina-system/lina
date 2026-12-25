//! Tries the old access of an ended sign-in at the server it was for.

use std::convert::Infallible;
use std::future::ready;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use serde_json::{Value, json};

use super::ending::{Check, Outcome, Why};
use super::held::OldAccess;
use super::proxy::{add_configured, now_epoch_secs};
use super::ssrf::{DnsResolver, SsrfError, check_oauth_endpoint, pinned_client};

const MAX_REPLY: usize = 64 * 1024;
const VERSION: &str = "2026-07-28";
/// The last revision that begins with `initialize`.
const OLDER_VERSION: &str = "2025-11-25";

enum Answer {
    Refused,
    Accepted,
    /// The server does not know the request, as one of an older revision.
    Unknown,
    Unclear,
}

/// Asks the server what it is, which calls no tool and reads no data of the account. It speaks for the access token only:
/// trying the refresh token would make new tokens.
pub(super) async fn run(access: &OldAccess, resolver: &dyn DnsResolver) -> Check {
    let (outcome, why) = match ask(access, resolver).await {
        // Without the headers of its entry, the server may have refused the request for their sake.
        Ok(Answer::Refused) if access.headers.is_none() => {
            (Outcome::Unchecked, Some(Why::EntryChanged))
        }
        Ok(Answer::Refused) => (Outcome::Refused, None),
        Ok(Answer::Accepted) => (Outcome::Accepted, None),
        Ok(Answer::Unknown | Answer::Unclear) => (Outcome::Unchecked, Some(Why::Unclear)),
        Err(why) => (Outcome::Unchecked, Some(why)),
    };
    let at = now_epoch_secs();
    let expires_at = access.record.tokens.expires_at;
    Check {
        at,
        outcome,
        why,
        expired: expires_at
            .filter(|_| outcome == Outcome::Refused)
            .map(|expires_at| expires_at <= at),
    }
}

async fn ask(access: &OldAccess, resolver: &dyn DnsResolver) -> Result<Answer, Why> {
    let url = &access.record.upstream_url;
    let target = check_oauth_endpoint(url, url, resolver)
        .await
        .map_err(|error| match error {
            SsrfError::DnsFailed { .. } | SsrfError::EmptyResolution(_) => Why::Unreachable,
            _ => Why::Blocked,
        })?;
    let client = pinned_client(&target).map_err(|_| Why::Unreachable)?;
    let no_headers = Value::Null;
    let send = async |own: HeaderMap, body: Value| -> Result<Answer, Why> {
        let entry = access.headers.as_ref().unwrap_or(&no_headers);
        let response = add_configured(client.post(target.url.clone()), entry, &own)
            .headers(own)
            .header(header::ACCEPT_ENCODING, "identity")
            .bearer_auth(&access.record.tokens.access_token)
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| Why::Unreachable)?;
        Ok(answer(response, &body["id"]).await)
    };

    let mut own = HeaderMap::from_iter([
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        ),
        (
            header::ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        ),
    ]);
    let older = own.clone();
    own.insert("mcp-protocol-version", HeaderValue::from_static(VERSION));
    own.insert("mcp-method", HeaderValue::from_static("server/discover"));
    let discover = json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {
        "io.modelcontextprotocol/protocolVersion": VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
    }}});
    let first = send(own, discover).await?;
    if !matches!(first, Answer::Unknown) {
        return Ok(first);
    }
    let initialize = json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {
        "protocolVersion": OLDER_VERSION,
        "capabilities": {},
        "clientInfo": {"name": "lina-core", "version": env!("CARGO_PKG_VERSION")},
    }});
    send(older, initialize).await
}

/// What the server answered to the request `id`.
async fn answer(response: reqwest::Response, id: &Value) -> Answer {
    match response.status() {
        StatusCode::UNAUTHORIZED => return Answer::Refused,
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
            return Answer::Unknown;
        }
        status if !status.is_success() => return Answer::Unclear,
        _ => {}
    }
    let events = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
    // A reply that breaks off or is too long ends here, like one without an answer.
    let body = response.bytes_stream().scan(MAX_REPLY, |left, chunk| {
        let part = chunk
            .ok()
            .filter(|_| *left > 0)
            .map(|chunk| chunk.slice(..chunk.len().min(*left)));
        *left -= part.as_ref().map_or(0, Bytes::len);
        ready(part.map(Ok::<_, Infallible>))
    });
    if !events {
        let bytes: Vec<u8> = body
            .fold(Vec::new(), |mut all, part| {
                let Ok(part) = part;
                all.extend_from_slice(&part);
                ready(all)
            })
            .await;
        return judge(&bytes, id).unwrap_or(Answer::Unclear);
    }
    let mut events = std::pin::pin!(body.eventsource());
    while let Some(Ok(event)) = events.next().await {
        if let Some(answer) = judge(event.data.as_bytes(), id) {
            return answer;
        }
    }
    Answer::Unclear
}

/// None for a message that does not answer the request `id`, such as a notification or a request of the server.
fn judge(message: &[u8], id: &Value) -> Option<Answer> {
    let message: Value = serde_json::from_slice(message).ok()?;
    if message["id"] != *id {
        return None;
    }
    if message.get("result").is_some() {
        Some(Answer::Accepted)
    } else {
        message.get("error").map(|_| Answer::Unknown)
    }
}
