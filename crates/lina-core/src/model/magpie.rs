use std::error::Error;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Response, Url};
use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use super::{Completion, Message, Model, ModelError, Request, stream};

pub(super) const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_CHARS: usize = 512;

/// The one model client: magpie's OpenAI-compatible chat completions, streamed.
pub struct Magpie {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
}

impl Magpie {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self, ModelError> {
        // An empty key would make every redaction match everywhere.
        if api_key.is_empty() {
            return Err(plain("the magpie API key is empty"));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| plain("the magpie API key is not a valid header value"))?;
        authorization.set_sensitive(true);
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            // Patience between bytes, not for the whole answer: a long turn may stream for a long time.
            .read_timeout(Duration::from_secs(1800))
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|error| {
                failure("cannot build the HTTP client", &error.to_string(), api_key)
            })?;
        Ok(Self {
            http,
            endpoint: endpoint(base_url)?,
            key: api_key.to_owned(),
            authorization,
        })
    }

    async fn send(&self, request: &Request<'_>) -> Result<Response, ModelError> {
        let session = HeaderValue::from_str(request.conversation)
            .map_err(|_| plain("the conversation id is not a valid header value"))?;
        let messages: Vec<Value> =
            std::iter::once(json!({"role": "system", "content": request.system}))
                .chain(request.messages.iter().map(message))
                .collect();
        let mut body = json!({
            "model": request.model,
            "reasoning_effort": request.effort,
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": messages,
        });
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|function| json!({"type": "function", "function": function}))
                .collect();
        }
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .header("session-id", session)
            .json(&body)
            .send()
            .await
            .map_err(|error| transport(&error, &self.key))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let body = if (400..600).contains(&status) {
            tokio::time::timeout(Duration::from_secs(1), error_body(&mut response))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        Err(failure(
            &format!("magpie returned HTTP {status}"),
            error_message(body.as_ref().unwrap_or(&Value::Null)),
            &self.key,
        ))
    }
}

impl Model for Magpie {
    async fn complete(
        &self,
        request: Request<'_>,
        text: Sender<String>,
    ) -> Result<Completion, ModelError> {
        let response = self.send(&request).await?;
        stream::read(response, &text, &self.key).await
    }
}

fn message(message: &Message) -> Value {
    match message {
        Message::User(content) => json!({"role": "user", "content": content}),
        Message::Assistant { content, calls } if calls.is_empty() => {
            json!({"role": "assistant", "content": content})
        }
        Message::Assistant { content, calls } => {
            json!({"role": "assistant", "content": content, "tool_calls": calls})
        }
        Message::Tool { call, content } => {
            json!({"role": "tool", "tool_call_id": call, "content": content})
        }
    }
}

fn endpoint(base_url: &str) -> Result<Url, ModelError> {
    // The URL itself stays out of the message: it may carry credentials.
    let invalid = || plain("invalid model endpoint");
    let mut url = Url::parse(base_url).map_err(|_| invalid())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    let loopback = match url.host() {
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
        _ => false,
    };
    match url.scheme() {
        "http" if loopback => {}
        "https" => {}
        _ => return Err(invalid()),
    }
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with("/chat/completions") {
        path.to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    url.set_path(&path);
    Ok(url)
}

async fn error_body(response: &mut Response) -> Option<Value> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_ERROR_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

pub(super) fn error_message(body: &Value) -> &str {
    let error = body.get("error").filter(|v| v.is_object()).unwrap_or(body);
    error["message"].as_str().unwrap_or_default()
}

pub(super) fn transport(error: &reqwest::Error, key: &str) -> ModelError {
    // reqwest's own text only names the URL; the cause at the bottom says what happened.
    let mut cause: &dyn Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    failure("model request failed", &cause.to_string(), key)
}

/// Provider text is untrusted: strip control characters, redact the key and cap it (lina#917).
pub(super) fn failure(context: &str, detail: &str, key: &str) -> ModelError {
    let clean: String = detail.chars().filter(|ch| !ch.is_control()).collect();
    let clean = clean.replace(key, "[REDACTED]");
    let clean = clean.trim();
    ModelError {
        message: if clean.is_empty() {
            context.to_owned()
        } else {
            let capped: String = clean.chars().take(MAX_DETAIL_CHARS).collect();
            format!("{context}: {capped}")
        },
    }
}

pub(super) fn plain(message: &str) -> ModelError {
    ModelError {
        message: message.to_owned(),
    }
}
