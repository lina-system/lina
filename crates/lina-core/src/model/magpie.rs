use std::collections::HashSet;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Response, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use super::{
    Completion, Embed, MAX_TEXT, Message, Model, ModelError, Out, Purpose, Request, WIDTH, stream,
};
use crate::failure::Cause;
use crate::store::{Store, StoreError, Transaction};

const RECORD: &str = "INSERT INTO memory.model_calls
        (agent_id, purpose, turn_id, run_id, model, usage, started_at, duration_ms, first_token_ms, failed)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";

pub(super) const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_CHARS: usize = 512;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// A search waits on its query's vector inside a tool call, so a call that hangs must fail well within the tool limit.
const EMBED_TIMEOUT: Duration = Duration::from_secs(30);
/// The one short text of the start-up embeddings call.
const PROBE_TEXT: &str = "ping";
/// The bare model id. A route prefix belongs to one gateway, so it is not part of the default. The name keys every
/// stored vector.
const EMBEDDING_MODEL: &str = "qwen3-embedding-8b";

/// The one model client: magpie's OpenAI-compatible chat completions, streamed.
pub struct Magpie {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
    embedding_model: String,
    /// Set when the embed refiner must not ask again. The start-up embeddings call or a later one was refused as an
    /// unknown model, or the start-up call answered a vector narrower than the store's.
    embed_stopped: Arc<AtomicBool>,
    /// The models that refused a request with image parts, for the life of the process: magpie alone knows which take
    /// images, so a model's later requests carry the summary of each message with images straight away.
    refused: Mutex<HashSet<String>>,
    /// Where each chat request is recorded. A client that reads the gateway's lists has none.
    store: Option<Store>,
}

/// One chat request that reached the gateway: when it started and the reply to read.
struct Sent {
    response: Response,
    started: SystemTime,
    began: Instant,
}

/// The most tokens the engine asks a model to write in one answer. The core's own requests name none and leave it to
/// the gateway; the engine's model table needs a number.
const ENGINE_MAX_OUTPUT: u64 = 16_384;

/// What `memory.model_calls` keeps of one request's course.
pub(crate) struct Course {
    pub(crate) started: SystemTime,
    pub(crate) duration: Duration,
    pub(crate) first_token: Option<Duration>,
    /// In the gateway's shape: `prompt_tokens`, `completion_tokens`, `total_tokens` and the rest.
    pub(crate) usage: Option<Value>,
    pub(crate) failed: bool,
}

fn millis(duration: Duration) -> i32 {
    i32::try_from(duration.as_millis()).unwrap_or(i32::MAX)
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
            embedding_model: EMBEDDING_MODEL.to_owned(),
            embed_stopped: Arc::new(AtomicBool::new(false)),
            refused: Mutex::default(),
            store: None,
        })
    }

    /// `model` as the engine reaches it through this gateway (docs/core/engine.md): the base URL and key this client
    /// was made with. The address and key reach the engine only in the `open` frame.
    pub fn engine_model(
        &self,
        model: &str,
        context_window: u64,
        reasoning: bool,
    ) -> crate::wire::frame::Model {
        crate::wire::frame::Model {
            id: model.to_owned(),
            api: "openai-completions".to_owned(),
            base_url: self.below("").to_string(),
            api_key: Some(self.key.clone()),
            context_window,
            max_output: ENGINE_MAX_OUTPUT,
            reasoning,
            images: !self.refused().contains(model),
        }
    }

    /// Remembers that `model` refuses image parts, after it took the same request without them.
    pub(crate) fn refuse(&self, model: &str) {
        self.refused().insert(model.to_owned());
    }

    /// The same client with `model` embedding in place of the default.
    pub fn with_embedding_model(mut self, model: String) -> Self {
        self.embedding_model = model;
        self
    }

    /// The same client, writing a row of `memory.model_calls` for each chat request it sends.
    pub fn recording(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// The embeddings client beside this one: the same connection pool, base URL and key.
    pub fn embedding(&self) -> Embedding {
        Embedding {
            http: self.http.clone(),
            endpoint: self.below("/embeddings"),
            key: self.key.clone(),
            authorization: self.authorization.clone(),
            model: self.embedding_model.clone(),
            stopped: Arc::clone(&self.embed_stopped),
        }
    }

    /// Asks the gateway to embed one short text with the embedding model, as the refiner will, and stops the refiner
    /// when the gateway refuses the name as unknown or answers a vector narrower than the store's. A name that answers
    /// is on, whether or not `GET /models` lists it. A call that fails for another reason (the gateway unreachable, a
    /// 5xx, a limit, no answer within the read timeout) leaves the refiner to try, as an unread list did, and a later
    /// refusal of the name stops it.
    pub async fn probe_embedding(&self) {
        let embedding = self.embedding();
        let texts = [PROBE_TEXT.to_owned()];
        match tokio::time::timeout(READ_TIMEOUT, embedding.fetch(&texts)).await {
            Ok(Ok(vectors)) => {
                if let Some(width) = vectors.iter().map(Vec::len).find(|width| *width < WIDTH) {
                    embedding.stop();
                    eprintln!(
                        "lina-core: the embedding model {} answered a vector of {width} values, narrower than the {WIDTH} the store keeps; embedding is off. Set LINA_EMBEDDING_MODEL to a model that answers {WIDTH} or more. The name keys every stored vector",
                        self.embedding_model
                    );
                }
            }
            Ok(Err(error)) if crate::refine::embed::unknown_model(&error) => {
                crate::refine::embed::report_unknown(&embedding, error);
            }
            Ok(Err(error)) => eprintln!(
                "lina-core: the embedding model {} was not checked at start: {}",
                self.embedding_model,
                error.into_message()
            ),
            Err(_) => eprintln!(
                "lina-core: the embedding model {} was not checked at start: no answer within {} s",
                self.embedding_model,
                READ_TIMEOUT.as_secs()
            ),
        }
    }

    /// The URL of `path` below the base URL.
    fn below(&self, path: &str) -> Url {
        let mut url = self.endpoint.clone();
        let base = url.path().trim_end_matches("/chat/completions").to_owned();
        url.set_path(&format!("{base}{path}"));
        url
    }

    /// Sends the request with the image parts of its owner's messages and tool results, unless its model refused them
    /// before. A model that refuses them gets the same request once more with their summaries, and is remembered when
    /// it takes that.
    async fn send(&self, request: &Request<'_>) -> Result<Sent, ModelError> {
        let images = request.messages.iter().any(|message| {
            matches!(message, Message::User { parts, .. } | Message::Tool { parts, .. } if !parts.is_empty())
        }) && !self.refused().contains(request.model);
        match self.post(request, images).await {
            Err(ModelError::Final { .. }) if images => {
                let response = self.post(request, false).await?;
                self.refuse(request.model);
                Ok(response)
            }
            answer => answer,
        }
    }

    fn refused(&self) -> MutexGuard<'_, HashSet<String>> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One POST, which has its row: a failed one writes it here, and a reply that came is read by [`Model::complete`],
    /// which writes the row when the reply ends.
    async fn post(&self, request: &Request<'_>, images: bool) -> Result<Sent, ModelError> {
        let started = SystemTime::now();
        let began = Instant::now();
        match self.open(request, images).await {
            Ok(response) => Ok(Sent {
                response,
                started,
                began,
            }),
            Err(error) => {
                let course = Course {
                    started,
                    duration: began.elapsed(),
                    first_token: None,
                    usage: None,
                    failed: true,
                };
                self.record(request, course).await;
                Err(error)
            }
        }
    }

    /// Writes the row of one request. A row that cannot be written is reported and never fails the call.
    async fn record(&self, request: &Request<'_>, course: Course) {
        let Some(store) = &self.store else {
            return;
        };
        let written = match request.purpose.agent() {
            Some(agent) => {
                store
                    .scoped(agent, async |transaction| {
                        record(transaction, request.purpose, request.model, &course).await
                    })
                    .await
            }
            None => {
                store
                    .shared(async |transaction| {
                        record(transaction, request.purpose, request.model, &course).await
                    })
                    .await
            }
        };
        if let Err(error) = written {
            eprintln!("lina-core: a model call's row is not written: {error}");
        }
    }

    async fn open(&self, request: &Request<'_>, images: bool) -> Result<Response, ModelError> {
        let session = session_header(request.conversation)?;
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
        let mut url = self.below(path);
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
        let sent = self.send(&request).await?;
        let label = format!(
            "{} {} {}",
            request.conversation, request.model, request.effort
        );
        let mut first = None;
        let result = stream::read(sent.response, &text, &self.key, &label, &mut first).await;
        let course = Course {
            started: sent.started,
            duration: sent.began.elapsed(),
            first_token: first.map(|at| at.duration_since(sent.began)),
            usage: result.as_ref().ok().and_then(|done| done.usage.clone()),
            failed: result.is_err(),
        };
        self.record(&request, course).await;
        result
    }
}

/// Writes the row of one model call of `model`, whoever made it: this client, or the engine for a turn.
pub(crate) async fn record(
    transaction: &Transaction<'_>,
    purpose: Purpose<'_>,
    model: &str,
    course: &Course,
) -> Result<(), StoreError> {
    transaction
        .execute(
            RECORD,
            &[
                &purpose.agent().map(|agent| agent.as_str()),
                &purpose.name(),
                &purpose.turn(),
                &purpose.run(),
                &model,
                &course.usage,
                &course.started,
                &millis(course.duration),
                &course.first_token.map(millis),
                &course.failed,
            ],
        )
        .await?;
    Ok(())
}

/// Magpie's embeddings. A failed call is not repeated here: the refine loop asks again at its next wake, and a search
/// answers from its words. A model the gateway refuses as unknown is not asked again.
#[derive(Clone)]
pub struct Embedding {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
    model: String,
    stopped: Arc<AtomicBool>,
}

impl Embedding {
    /// Whether the embed refiner may ask.
    pub(crate) fn asking(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed)
    }

    /// The gateway refused the model as unknown. The refiner does not ask again until the process starts again.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

#[derive(Deserialize)]
struct Embedded {
    data: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    index: usize,
    embedding: Vec<f32>,
}

impl Embedding {
    /// One embeddings call, the vectors as the gateway answered them.
    async fn fetch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        let fail = |message| ModelError::Final {
            cause: Cause::Unreachable,
            message,
        };
        let input: Vec<&str> = texts
            .iter()
            .map(|text| {
                text.char_indices()
                    .nth(MAX_TEXT)
                    .map_or(text.as_str(), |(at, _)| &text[..at])
            })
            .collect();
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .timeout(EMBED_TIMEOUT)
            .json(&json!({
                "model": self.model,
                "input": input,
                "encoding_format": "float",
                "dimensions": WIDTH,
            }))
            .send()
            .await
            .map_err(|error| fail(transport(&error, &self.key)))?;
        let status = response.status();
        if !status.is_success() {
            let body = tokio::time::timeout(Duration::from_secs(1), error_body(&mut response))
                .await
                .ok()
                .flatten();
            let message = failure(
                &format!("magpie returned HTTP {}", status.as_u16()),
                error_message(body.as_ref().unwrap_or(&Value::Null)),
                &self.key,
            );
            if too_long(status.as_u16(), body.as_ref().unwrap_or(&Value::Null)) {
                return Err(ModelError::TooLong { message });
            }
            // A 404 is the model, and the same name will 404 on the next pass. A limit or an unreachable gateway is
            // not, so those stay failures the refiner asks again.
            if status.as_u16() == 404 {
                return Err(ModelError::Final {
                    cause: Cause::Refused,
                    message,
                });
            }
            return Err(fail(message));
        }
        let mut answer: Embedded = response
            .json()
            .await
            .map_err(|error| fail(transport(&error, &self.key)))?;
        answer.data.sort_by_key(|vector| vector.index);
        if answer.data.len() != texts.len() {
            return Err(fail(format!(
                "magpie answered {} vectors for {} texts",
                answer.data.len(),
                texts.len()
            )));
        }
        Ok(answer
            .data
            .into_iter()
            .map(|vector| vector.embedding)
            .collect())
    }
}

impl Embed for Embedding {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        self.fetch(texts)
            .await?
            .into_iter()
            .map(|vector| {
                matryoshka(vector).ok_or_else(|| ModelError::Final {
                    cause: Cause::Unreachable,
                    message: format!("magpie answered a vector narrower than {WIDTH}"),
                })
            })
            .collect()
    }

    fn model(&self) -> &str {
        &self.model
    }
}

/// The first WIDTH values, L2-normalised again; None for a narrower vector, which is never padded.
fn matryoshka(mut vector: Vec<f32>) -> Option<Vec<f32>> {
    if vector.len() < WIDTH {
        return None;
    }
    vector.truncate(WIDTH);
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    // A zero vector stays zero rather than turning into NaN.
    let norm = norm.max(f32::MIN_POSITIVE);
    vector.iter_mut().for_each(|value| *value /= norm);
    Some(vector)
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
pub(crate) const TOO_LONG: [&str; 5] = [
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

fn session_header(conversation: &str) -> Result<HeaderValue, ModelError> {
    let invalid = || ModelError::Final {
        cause: Cause::Refused,
        message: "the conversation id is not a valid header value".into(),
    };
    if conversation.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(invalid());
    }
    if conversation.is_ascii() {
        return HeaderValue::from_str(conversation).map_err(|_| invalid());
    }
    let mut encoded = String::with_capacity(conversation.len());
    for byte in conversation.bytes() {
        if byte == b'%' || byte >= 0x80 {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        } else {
            encoded.push(byte as char);
        }
    }
    HeaderValue::from_str(&encoded).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_header_encodes_non_ascii_slugs_and_keeps_ascii() {
        let ascii = session_header("alice:person:owner").expect("ascii slug");
        assert_eq!(ascii.to_str().unwrap(), "alice:person:owner");

        let korean = session_header("alice:person:홍길동").expect("korean slug");
        let wiki = session_header("나비").expect("bare korean slug");
        assert_ne!(korean, wiki);
        assert_eq!(
            korean.to_str().unwrap(),
            "alice:person:%ED%99%8D%EA%B8%B8%EB%8F%99"
        );
        assert_eq!(wiki.to_str().unwrap(), "%EB%82%98%EB%B9%84");

        let err = session_header("bad\r\nid").unwrap_err();
        assert!(matches!(
            err,
            ModelError::Final {
                cause: Cause::Refused,
                ..
            }
        ));
    }
}
