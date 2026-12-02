//! The Streamable HTTP transport: each message is a POST, and its answer is one JSON body or an event stream that
//! carries the response, and before it any requests of the server, which go to that POST's call, and any notice that
//! its tool list changed. The session id the server gives at initialize, and the protocol version it settles on, go on
//! every later request. With OAuth on, each POST carries the stored access token, and one the server refuses is
//! replaced once before the POST is sent again.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};

use super::oauth::{self, OAuth};
use super::{Asked, LIST_CHANGED, PROTOCOL, hand, is_response, outcome, reply_to};

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";

pub struct Http {
    client: Client,
    url: String,
    headers: HeaderMap,
    session: Mutex<Option<String>>,
    version: Mutex<Option<String>>,
    next: AtomicU64,
    /// Set when the server says its tool list changed.
    changed: Arc<AtomicBool>,
    /// The stored sign-in, for a server with `auth: "oauth"`; shared with a refresh that outlives its request.
    sign_in: Option<Arc<OAuth>>,
}

fn show(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

impl Http {
    pub fn new(
        url: &str,
        headers: &BTreeMap<String, String>,
        sign_in: Option<OAuth>,
        changed: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let key = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("'{name}' is not a header name"))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| format!("the value of header '{name}' is not valid"))?;
            map.insert(key, value);
        }
        Ok(Self {
            client: Client::builder().build().map_err(show)?,
            url: url.to_owned(),
            headers: map,
            session: Mutex::new(None),
            version: Mutex::new(None),
            next: AtomicU64::new(1),
            changed,
            sign_in: sign_in.map(Arc::new),
        })
    }

    /// The tokens it holds now, for the server to mask.
    pub fn secrets(&self) -> Vec<String> {
        self.sign_in
            .as_deref()
            .map(OAuth::secrets)
            .unwrap_or_default()
    }

    /// Sends one message and returns its answer when the server took it. With OAuth on, a refused token is replaced
    /// and the message sent once more; a second refusal means the stored sign-in is no good.
    async fn post(&self, body: &Value) -> Result<Response, String> {
        let Some(sign_in) = &self.sign_in else {
            return accepted(self.send(body, None).await?);
        };
        let bearer = sign_in.bearer();
        let response = self.send(body, Some(&bearer)).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return accepted(response);
        }
        sign_in.refused(&self.client, &bearer).await?;
        let response = self.send(body, Some(&sign_in.bearer())).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(oauth::REFUSED.to_owned());
        }
        accepted(response)
    }

    /// One POST of the message with the session's headers, and this access token when given.
    async fn send(&self, body: &Value, bearer: Option<&str>) -> Result<Response, String> {
        let mut request = self
            .client
            .post(&self.url)
            .headers(self.headers.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .json(body);
        for (header, held) in [(SESSION, &self.session), (VERSION, &self.version)] {
            if let Some(value) = held.lock().unwrap_or_else(PoisonError::into_inner).clone() {
                request = request.header(header, value);
            }
        }
        if let Some(bearer) = bearer {
            request = request.bearer_auth(bearer);
        }
        request.send().await.map_err(show)
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        asked: Option<&Asked>,
    ) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let response = self
            .post(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        if let Some(session) = response
            .headers()
            .get(SESSION)
            .and_then(|v| v.to_str().ok())
        {
            *self.session.lock().unwrap_or_else(PoisonError::into_inner) = Some(session.to_owned());
        }
        let streamed = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|kind| kind.starts_with("text/event-stream"));
        let message = if streamed {
            self.first_event(response, id, asked).await?
        } else {
            find(response.json().await.map_err(show)?, id)
                .ok_or("the answer holds no response to the request")?
        };
        let result = outcome(&message)?;
        if method == "initialize" {
            let version = result["protocolVersion"].as_str().unwrap_or(PROTOCOL);
            *self.version.lock().unwrap_or_else(PoisonError::into_inner) = Some(version.to_owned());
        }
        Ok(result)
    }

    pub async fn notify(&self, method: &str) -> Result<(), String> {
        self.post(&json!({"jsonrpc": "2.0", "method": method}))
            .await
            .map(drop)
    }

    pub async fn respond(&self, response: &Value) -> Result<(), String> {
        self.post(response).await.map(drop)
    }

    /// The first event of the stream that is the response to request `id`. A request of the server before it, such as a
    /// ping the server waits on, goes to `asked`, or when no call takes it gets [`reply_to`]'s answer in a POST of its
    /// own; a tool list change sets `changed`, other notifications are skipped.
    async fn first_event(
        &self,
        response: Response,
        id: u64,
        asked: Option<&Asked>,
    ) -> Result<Value, String> {
        let mut events = response.bytes_stream().eventsource();
        while let Some(event) = events.next().await {
            let event = event.map_err(|error| format!("the event stream broke: {error}"))?;
            let Ok(message) = serde_json::from_str::<Value>(&event.data) else {
                continue;
            };
            if let Some(reply) = reply_to(&message) {
                if hand(asked, message).is_some() {
                    self.respond(&reply).await?;
                }
            } else if message["method"] == LIST_CHANGED {
                self.changed.store(true, Ordering::Relaxed);
            } else if let Some(message) = find(message, id) {
                return Ok(message);
            }
        }
        Err("the event stream ended without a response".to_owned())
    }
}

/// The answer of a POST the server took, or its HTTP status as the error.
fn accepted(response: Response) -> Result<Response, String> {
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    Ok(response)
}

/// The response to request `id` in one body, which is a message or a batch.
fn find(body: Value, id: u64) -> Option<Value> {
    let answers = |message: &Value| is_response(message) && message["id"].as_u64() == Some(id);
    match body {
        Value::Array(messages) => messages.into_iter().find(answers),
        message => answers(&message).then_some(message),
    }
}
