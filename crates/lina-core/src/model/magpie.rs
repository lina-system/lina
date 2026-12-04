use std::collections::HashSet;
use std::error::Error;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Response, Url};
use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use super::{Completion, Message, Model, ModelError, Out, Request, stream};
use crate::failure::Cause;

pub(super) const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_CHARS: usize = 512;
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The one model client: magpie's OpenAI-compatible chat completions, streamed.
pub struct Magpie {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
    /// The models that refused a request with image parts, for the life of the process: magpie alone knows which take
    /// images, so a model's later requests carry the summary of each message with images straight away.
    refused: Mutex<HashSet<String>>,
}

impl Magpie {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self, ModelError> {
        Self::build(base_url, api_key).map_err(|message| ModelError::Final {
            cause: Cause::Unreachable,
            message,
        })
    }

    fn build(base_url: &str, api_key: &str) -> Result<Self, String> {
        // An empty key would make every redaction match everywhere.
        if api_key.is_empty() {
            return Err("the magpie API key is empty".into());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {api_key}"))
            .map_err(|_| "the magpie API key is not a valid header value")?;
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
            refused: Mutex::default(),
        })
    }

    /// Sends the request with the image parts of its owner's messages and tool results, unless its model refused them
    /// before. A model that refuses them gets the same request once more with their summaries, and is remembered when
    /// it takes that.
    async fn send(&self, request: &Request<'_>) -> Result<Response, ModelError> {
        let images = request.messages.iter().any(|message| {
            matches!(message, Message::User { parts, .. } | Message::Tool { parts, .. } if !parts.is_empty())
        }) && !self.refused().contains(request.model);
        match self.post(request, images).await {
            Err(ModelError::Final { .. }) if images => {
                let response = self.post(request, false).await?;
                self.refused().insert(request.model.to_owned());
                Ok(response)
            }
            answer => answer,
        }
    }

    fn refused(&self) -> MutexGuard<'_, HashSet<String>> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn post(&self, request: &Request<'_>, images: bool) -> Result<Response, ModelError> {
        let session =
            HeaderValue::from_str(request.conversation).map_err(|_| ModelError::Final {
                cause: Cause::Refused,
                message: "the conversation id is not a valid header value".into(),
            })?;
        let messages: Vec<Value> =
            std::iter::once(json!({"role": "system", "content": request.system}))
                .chain(request.messages.iter().map(|each| message(each, images)))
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
            .map_err(|error| ModelError::Retry {
                after: None,
                cause: Cause::Unreachable,
                message: transport(&error, &self.key),
            })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let body = if (400..600).contains(&status) {
            tokio::time::timeout(Duration::from_secs(1), error_body(&mut response))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        let message = failure(
            &format!("magpie returned HTTP {status}"),
            error_message(body.as_ref().unwrap_or(&Value::Null)),
            &self.key,
        );
        Err(match status {
            429 => ModelError::Retry {
                after,
                cause: Cause::Limit {
                    // The header is the provider's: a wait past the clock's range names no time.
                    resets: after.and_then(|after| SystemTime::now().checked_add(after)),
                },
                message,
            },
            408 | 500..=599 => ModelError::Retry {
                after,
                cause: Cause::Unreachable,
                message,
            },
            _ if too_long(status, body.as_ref().unwrap_or(&Value::Null)) => {
                ModelError::TooLong { message }
            }
            400..=499 => ModelError::Final {
                cause: Cause::Refused,
                message,
            },
            _ => ModelError::Final {
                cause: Cause::Unreachable,
                message,
            },
        })
    }
}

impl Magpie {
    /// One GET below the base URL, as JSON. A read never waits on magpie longer than READ_TIMEOUT. The error says
    /// what failed and never repeats what magpie answered: it is shown to the app.
    pub async fn read(&self, route: &str) -> Result<Value, ModelError> {
        let (path, query) = route
            .split_once('?')
            .map_or((route, None), |(path, query)| (path, Some(query)));
        let mut url = self.endpoint.clone();
        let base = url.path().trim_end_matches("/chat/completions").to_owned();
        url.set_path(&format!("{base}{path}"));
        url.set_query(query);
        let fail = |what: &str| ModelError::Final {
            cause: Cause::Unreachable,
            message: format!("magpie GET {path}: {what}"),
        };
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .timeout(READ_TIMEOUT)
            .send()
            .await
            .map_err(|_| fail("not reachable"))?;
        if !response.status().is_success() {
            return Err(fail(&format!("HTTP {}", response.status().as_u16())));
        }
        response.json().await.map_err(|_| fail("answered no JSON"))
    }
}

impl Model for Magpie {
    async fn complete(
        &self,
        request: Request<'_>,
        text: Sender<Out>,
    ) -> Result<Completion, ModelError> {
        let response = self.send(&request).await?;
        let label = format!(
            "{} {} {}",
            request.conversation, request.model, request.effort
        );
        stream::read(response, &text, &self.key, &label).await
    }
}

/// A user or tool message's content is its parts when the request sends images, else its text.
fn message(message: &Message, images: bool) -> Value {
    match message {
        Message::User { parts, .. } if images && !parts.is_empty() => {
            json!({"role": "user", "content": parts})
        }
        Message::User { content, .. } => json!({"role": "user", "content": content}),
        Message::Assistant { content, calls } if calls.is_empty() => {
            json!({"role": "assistant", "content": content})
        }
        Message::Assistant { content, calls } => {
            json!({"role": "assistant", "content": content, "tool_calls": calls})
        }
        Message::Tool { call, parts, .. } if images && !parts.is_empty() => {
            json!({"role": "tool", "tool_call_id": call, "content": parts})
        }
        Message::Tool { call, content, .. } => {
            json!({"role": "tool", "tool_call_id": call, "content": content})
        }
    }
}

fn endpoint(base_url: &str) -> Result<Url, String> {
    // The URL itself stays out of the message: it may carry credentials.
    let invalid = || String::from("invalid model endpoint");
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

/// The words providers refuse an over-long prompt with, as magpie passes them on.
const TOO_LONG: [&str; 5] = [
    "context length",
    "context window",
    "maximum context",
    "prompt is too long",
    "too many tokens",
];

/// Whether magpie refused the request as longer than the model's context window.
fn too_long(status: u16, body: &Value) -> bool {
    let error = body.get("error").filter(|v| v.is_object()).unwrap_or(body);
    let message = error_message(body).to_lowercase();
    matches!(status, 400 | 413)
        && (error["code"] == "context_length_exceeded"
            || TOO_LONG.iter().any(|words| message.contains(words)))
}

pub(super) fn error_message(body: &Value) -> &str {
    let error = body.get("error").filter(|v| v.is_object()).unwrap_or(body);
    error["message"].as_str().unwrap_or_default()
}

pub(super) fn transport(error: &reqwest::Error, key: &str) -> String {
    // reqwest's own text only names the URL; the cause at the bottom says what happened.
    let mut cause: &dyn Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    failure("model request failed", &cause.to_string(), key)
}

/// Provider text is untrusted: strip control characters, redact the key and cap it (lina#917).
pub(super) fn failure(context: &str, detail: &str, key: &str) -> String {
    let clean: String = detail.chars().filter(|ch| !ch.is_control()).collect();
    let clean = clean.replace(key, "[REDACTED]");
    let clean = clean.trim();
    if clean.is_empty() {
        context.to_owned()
    } else {
        let capped: String = clean.chars().take(MAX_DETAIL_CHARS).collect();
        format!("{context}: {capped}")
    }
}
