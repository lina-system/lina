use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{Body, Client, Response, Url};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::outage::{Degraded, Outages};
use super::{
    CacheRow, Completion, Embed, EmbedFor, Index, MAX_TEXT, ModelError, Purpose, Request, RunKey,
    Width, stream,
};
use crate::permissions::redact;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::failure::Cause;
use crate::wire::frame::{FailureKind, TokenField, Usage};

const RECORD: &str = "INSERT INTO public.model_calls
        (agent_id, purpose, turn_id, model, usage, started_at, duration_ms, first_token_ms, failed, texts, run_id,
         request_id, reasoning_effort, selection, digest, conversation_id, cache_evidence, response_model, failure, status)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)
    ON CONFLICT ON CONSTRAINT model_calls_run_request_key DO NOTHING
    RETURNING call_id";
/// Whether the row a request already left under the same run and request id says what this one does. A row this
/// transaction cannot see, another agent's, is not the same.
const SAME: &str = "SELECT agent_id IS NOT DISTINCT FROM $1 AND purpose = $2 AND turn_id IS NOT DISTINCT FROM $3
        AND model = $4
        AND usage IS NOT DISTINCT FROM $5 AND started_at = $6 AND duration_ms = $7
        AND first_token_ms IS NOT DISTINCT FROM $8 AND failed = $9 AND texts IS NOT DISTINCT FROM $10
        AND reasoning_effort IS NOT DISTINCT FROM $13 AND selection IS NOT DISTINCT FROM $14 AND digest IS NOT DISTINCT FROM $15
        AND conversation_id IS NOT DISTINCT FROM $16 AND cache_evidence IS NOT DISTINCT FROM $17
        AND response_model IS NOT DISTINCT FROM $18 AND failure IS NOT DISTINCT FROM $19
        AND status IS NOT DISTINCT FROM $20
    FROM public.model_calls WHERE run_id = $11 AND request_id = $12";

/// The one model a run's chat calls name, summaries left out; a run whose calls name several, or summaries only, has none
/// here, since the record does not say which model did the work. A run's calls are rows of its goal's agent, so a
/// transaction in another agent's scope, or in none, finds none of them.
const RUN_MODELS: &str = "SELECT run_id, min(model) FROM public.model_calls
    WHERE run_id = ANY($1) AND purpose <> 'summary' AND texts IS NULL
    GROUP BY run_id HAVING count(DISTINCT model) = 1";

pub async fn run_models(
    tx: &Transaction<'_>,
    runs: &[Uuid],
) -> Result<HashMap<Uuid, String>, StoreError> {
    Ok(tx
        .query(RUN_MODELS, &[&runs])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

pub(super) const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_DETAIL_CHARS: usize = 512;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// A search waits on its query's vector inside a tool call, so a call that hangs must fail well within the tool limit.
const EMBED_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TEXT: &str = "ping";
/// The bare model id; the name keys every stored vector.
/// Characters of the inputs of one request to the current index. The model's gateway refused a request of about 10,600
/// characters in all (lina#1533), whatever each input's tokens.
const REQUEST_CHARS: usize = 8_000;
/// Characters of one input piece. A model input holds at most 8,192 tokens; a script of two tokens a character still
/// fits. A piece the model still finds too long is split again, down to [`LEAST_PIECE_CHARS`].
const PIECE_CHARS: usize = 4_000;
const LEAST_PIECE_CHARS: usize = 250;
const ENGINE_MAX_OUTPUT: u64 = 16_384;

pub(crate) const TOO_LONG: [&str; 5] = [
    "context length",
    "context window",
    "maximum context",
    "prompt is too long",
    "too many tokens",
];

pub struct Refused {
    pub status: u16,
    pub retry_after: Option<HeaderValue>,
    pub message: String,
    /// None when the gateway gave no answer, so `status` is the core's own.
    pub gateway: Option<Gateway>,
}

/// What the gateway answered a refused request, for the record of the attempt: its HTTP status, and its `error.code`
/// only when that is one of [`SORTED_CODES`]. Nothing else of its answer is in it (lina#1408).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Gateway {
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
}

/// The codes the engine sorts a failure by (agent-runtime/lina/failure.ts).
const SORTED_CODES: [&str; 3] = ["model_not_found", "account_limit", "content_filter"];

impl Gateway {
    fn of(status: u16, body: &Value) -> Self {
        let code = body["error"]["code"].as_str();
        Self {
            status,
            code: SORTED_CODES.into_iter().find(|known| code == Some(known)),
        }
    }
}

/// Magpie's OpenAI-compatible chat completions client, streamed.
#[derive(Clone)]
pub struct Magpie {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
    index: Index,
    outages: Outages,
    /// Models that refused image parts in this process; later requests carry only text summaries.
    refused: Arc<Mutex<HashSet<String>>>,
    store: Option<Store>,
    require_recording: bool,
    /// How long the gateway keeps a model's cached start, by model id, as `serve --cache-life` sets it; a model not
    /// named has none known.
    cache_lives: BTreeMap<String, Duration>,
}

/// What a call's row says it was for and whose it was.
struct Row<'a> {
    agent: Option<&'a AgentId>,
    purpose: &'static str,
    turn: Option<Uuid>,
    key: Option<RunKey>,
    model: &'a str,
    choice: Option<(&'a str, &'a str)>,
    digest: Option<&'a Value>,
    cache: Option<CacheRow<'a>>,
    attempt: Attempt<'a>,
}

/// What a worker run's request says of its own attempt (lina#166): the model the gateway's response named, and how a
/// failed one failed. Every other caller's row keeps none of it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Attempt<'a> {
    pub(crate) response_model: Option<&'a str>,
    pub(crate) failure: Option<FailureKind>,
    pub(crate) status: Option<u16>,
}

/// What writing a request's row came to. Only a request sent under a node's id can find its row already there.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recorded {
    Written,
    /// The same request was sent again: its row says the same, and nothing more is written.
    Same,
    /// A row with this run and request id says something else, or is not this agent's.
    Differs,
}

impl<'a> Row<'a> {
    fn of(purpose: Purpose<'a>, model: &'a str) -> Self {
        Self {
            agent: purpose.agent(),
            purpose: purpose.name(),
            turn: purpose.turn(),
            key: purpose.key(),
            digest: match purpose {
                Purpose::GoalTurn { digest, .. } => digest,
                _ => None,
            },
            model,
            choice: None,
            cache: None,
            attempt: Attempt::default(),
        }
    }
}

/// A chat request on its way, and the one owner of its row. `settle` hands the row to a task of its own, which a caller
/// that stops waiting does not stop. A caller that stops before that drops this: a request that went out still leaves
/// its row, failed, with no usage, as its reply was never read; one that never went out leaves none.
struct Unended {
    store: Option<Store>,
    /// Set when the HTTP client reads the body to write it to an open connection. The gateway may or may not have
    /// received the request after that; before it, it has not.
    sent: Arc<AtomicBool>,
    agent: Option<AgentId>,
    purpose: &'static str,
    turn: Option<Uuid>,
    key: Option<RunKey>,
    model: String,
    choice: Option<(String, String)>,
    started: SystemTime,
    began: Instant,
}

impl Unended {
    fn settle(&mut self, course: Course, required: bool) -> Option<JoinHandle<bool>> {
        let store = self.store.take()?;
        let (agent, model) = (self.agent.take(), std::mem::take(&mut self.model));
        let (purpose, turn, key) = (self.purpose, self.turn, self.key);
        let choice = self.choice.take();
        Some(tokio::spawn(async move {
            let row = Row {
                agent: agent.as_ref(),
                purpose,
                turn,
                key,
                model: &model,
                choice: choice
                    .as_ref()
                    .map(|(effort, selection)| (effort.as_str(), selection.as_str())),
                digest: None,
                cache: None,
                attempt: Attempt::default(),
            };
            write(&store, &row, &course, required).await
        }))
    }
}

impl Drop for Unended {
    fn drop(&mut self) {
        if !self.sent.load(Ordering::SeqCst) {
            return;
        }
        let course = Course {
            started: self.started,
            duration: self.began.elapsed(),
            first_token: None,
            usage: None,
            failed: true,
            texts: None,
        };
        self.settle(course, false);
    }
}

pub(crate) struct Course {
    pub(crate) started: SystemTime,
    pub(crate) duration: Duration,
    pub(crate) first_token: Option<Duration>,
    pub(crate) usage: Option<Value>,
    pub(crate) failed: bool,
    /// How many texts an embedding request sent; a chat call sends none.
    pub(crate) texts: Option<i32>,
}

fn millis(duration: Duration) -> i32 {
    i32::try_from(duration.as_millis()).unwrap_or(i32::MAX)
}

fn final_err(cause: Cause, message: impl Into<String>) -> ModelError {
    ModelError::Final {
        cause,
        message: message.into(),
    }
}

async fn http_error(response: &mut Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let body = if (400..600).contains(&status) {
        tokio::time::timeout(Duration::from_secs(1), error_body(response))
            .await
            .ok()
            .flatten()
    } else {
        None
    }
    .unwrap_or(Value::Null);
    (status, body)
}

impl Magpie {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self, ModelError> {
        Self::build(base_url, api_key).map_err(|msg| final_err(Cause::Unreachable, msg))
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
            // None until LINA_EMBEDDING_MODEL names one: a store's served index comes from the store
            // (memory::reembed::serving), and a new store embeds nothing until one is named.
            index: Index {
                model: String::new(),
                width: Width::Current,
            },
            outages: Outages::default(),
            refused: Arc::default(),
            store: None,
            require_recording: false,
            cache_lives: BTreeMap::new(),
        })
    }

    pub fn engine_model(
        &self,
        model: &str,
        context_window: u64,
        reasoning: bool,
    ) -> crate::wire::frame::Model {
        crate::wire::frame::Model {
            base_url: self.below("").to_string(),
            api_key: Some(self.key.clone()),
            ..self.worker_model(model, context_window, reasoning)
        }
    }

    /// The route below a node's API where the core relays a run's chat requests (contracts/openapi/platform-node.yaml). The node sets
    /// each model's `base_url` to this route's prefix, `/runs/{run}/model`.
    pub const RELAY_ROUTE: &'static str = "/runs/{run}/model/chat/completions";

    /// A model as a node's engine takes it, with no address and no key: the node points it at the core's relay.
    pub fn worker_model(
        &self,
        model: &str,
        context_window: u64,
        reasoning: bool,
    ) -> crate::wire::frame::Model {
        crate::wire::frame::Model {
            id: model.to_owned(),
            api: "openai-completions".to_owned(),
            base_url: String::new(),
            api_key: None,
            context_window,
            max_output: ENGINE_MAX_OUTPUT,
            reasoning,
            images: !self.refused().contains(model),
        }
    }

    /// Sends a worker's request on. `sending` runs once the client reads the body to write it to an open connection, and
    /// no byte of the body leaves before it is done: the gateway may or may not have received the request after that;
    /// before it, it has not. When it fails, the request is not sent.
    pub async fn relay(
        &self,
        body: Vec<u8>,
        session: &str,
        sending: impl Future<Output = std::io::Result<()>> + Send + 'static,
    ) -> Result<Response, Refused> {
        let session = session_header(session).map_err(|_| Refused {
            status: 500,
            retry_after: None,
            message: "the session id is not a valid header value".to_owned(),
            gateway: None,
        })?;
        let length = body.len();
        let read = futures_util::stream::once(async move {
            sending.await?;
            Ok::<_, std::io::Error>(body)
        });
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .header("session-id", session)
            .header(CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(CONTENT_LENGTH, length)
            .body(Body::wrap_stream(read))
            .send()
            .await
            .map_err(|error| Refused {
                status: 502,
                retry_after: None,
                message: transport(&error, &self.key),
                gateway: None,
            })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let retry_after = response.headers().get(RETRY_AFTER).cloned();
        let (status, body) = http_error(&mut response).await;
        let message = failure(
            &format!("magpie returned HTTP {status}"),
            error_message(&body),
            &self.key,
        );
        Err(Refused {
            status,
            retry_after,
            message,
            gateway: Some(Gateway::of(status, &body)),
        })
    }

    pub(crate) fn refuse(&self, model: &str) {
        self.refused().insert(model.to_owned());
    }

    pub fn with_embedding_model(mut self, model: String) -> Self {
        self.index.model = model;
        self
    }

    pub(crate) fn with_index(mut self, index: Index) -> Self {
        self.index = index;
        self
    }

    pub fn with_cache_life(mut self, model: &str, life: Duration) -> Self {
        self.cache_lives.insert(model.to_owned(), life);
        self
    }

    /// The cache life set for exactly this model id: one model's route says nothing of another's.
    pub(crate) fn cache_life(&self, model: &str) -> Option<Duration> {
        self.cache_lives.get(model).copied()
    }

    pub fn recording(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    pub(crate) fn require_recording(mut self) -> Self {
        self.require_recording = true;
        self
    }

    pub fn embedding(&self) -> Embedding {
        Embedding {
            http: self.http.clone(),
            endpoint: self.below("/embeddings"),
            key: self.key.clone(),
            authorization: self.authorization.clone(),
            index: self.index.clone(),
            outages: self.outages.clone(),
            store: self.store.clone(),
        }
    }

    /// Probes the embedding model at startup and says what is wrong with it. The core starts either way.
    pub async fn probe_embedding(&self, store: &Store) {
        if self.index.model.is_empty() {
            return;
        }
        let model = &self.index.model;
        match self.probe(store, &self.index).await {
            Ok(()) => {}
            Err(ModelError::Width { answered, asked }) => eprintln!(
                "lina-core: the embedding model {model} answered a vector of {answered} values, not the {asked} asked for; embedding is off. Set LINA_EMBEDDING_MODEL to a model that answers {asked}. The name and the width key every stored vector"
            ),
            Err(ModelError::OtherModel { message }) => {
                eprintln!("lina-core: {message}; embedding is off until {model} answers");
            }
            Err(error) if crate::memory::refine::embed::unknown_model(&error) => {
                crate::memory::refine::embed::report_unknown(model, error);
            }
            Err(error) => eprintln!(
                "lina-core: the embedding model {model} was not checked at start: {}",
                error.into_message()
            ),
        }
    }

    /// Asks `index` for one vector. The request leaves its row in `store`, a failed one or one with no answer in time
    /// too.
    async fn probe(&self, store: &Store, index: &Index) -> Result<(), ModelError> {
        let embedding = self.embedding().for_index(index.clone());
        let texts = [PROBE_TEXT.to_owned()];
        let (started, began) = (SystemTime::now(), Instant::now());
        let (vectors, usage) =
            tokio::time::timeout(READ_TIMEOUT, embedding.fetch(&texts, Input::Document))
                .await
                .unwrap_or_else(|_| {
                    let late = format!("no answer within {} s", READ_TIMEOUT.as_secs());
                    (Err(final_err(Cause::Unreachable, late)), None)
                });
        self.outages.note(index, &vectors);
        let course = Course {
            started,
            duration: began.elapsed(),
            first_token: None,
            usage,
            failed: vectors.is_err(),
            texts: Some(1),
        };
        write(
            store,
            &Row::of(Purpose::Probe, &index.model),
            &course,
            false,
        )
        .await;
        vectors.map(drop)
    }

    /// Ends an embedding outage without a restart, for as long as the core runs. While there is one, it probes the
    /// served index each time `recheck` resolves. When the index answers, whoever asked it, `refine` is notified, so
    /// the rows left without a vector get theirs. A healthy index is never probed.
    pub async fn restore_embedding<F>(
        &self,
        store: &Store,
        refine: &Notify,
        recheck: impl Fn() -> F + Send + Sync,
    ) where
        F: Future<Output = ()> + Send,
    {
        loop {
            self.outages.until(true).await;
            loop {
                tokio::select! {
                    biased;
                    () = self.outages.until(false) => break,
                    () = recheck() => {}
                }
                // `lina-core reembed` can have changed the served index since.
                match store
                    .shared(async |tx| crate::memory::reembed::active(tx, &self.index).await)
                    .await
                {
                    Ok(served) => {
                        self.outages.serving(&served);
                        if !self.outages.degraded().is_empty() {
                            // A probe that fails leaves the outage as it is, already reported.
                            let _ = self.probe(store, &served).await;
                        }
                    }
                    Err(error) => crate::store::report(&error),
                }
            }
            eprintln!("lina-core: embedding answers again; indexing and vector search resume");
            refine.notify_one();
        }
    }

    fn below(&self, path: &str) -> Url {
        let mut url = self.endpoint.clone();
        let base = url.path().trim_end_matches("/chat/completions").to_owned();
        url.set_path(&format!("{base}{path}"));
        url
    }

    fn refused(&self) -> MutexGuard<'_, HashSet<String>> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn open(
        &self,
        request: &Request<'_>,
        session: HeaderValue,
        sent: &Arc<AtomicBool>,
    ) -> Result<Response, ModelError> {
        let mut body = json!({
            "model": request.model,
            "reasoning_effort": request.effort,
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"role": "system", "content": redact::stored(request.system)},
                {"role": "user", "content": redact::stored(request.input)},
            ],
        });
        // Constrain learning review output to a single valid JSON object (lina#157).
        if matches!(request.purpose, Purpose::LearningReview { .. }) {
            body["response_format"] = json!({"type": "json_object"});
        }
        let body = body.to_string().into_bytes();
        let length = body.len();
        let sent = Arc::clone(sent);
        // The client reads the body only once the request is on a connection, the point it leaves for the gateway.
        let read = futures_util::stream::once(async move {
            sent.store(true, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(body)
        });
        let mut req = self
            .http
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .header("session-id", session)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, length)
            .body(Body::wrap_stream(read));
        if let Some(request_id) = request.purpose.request_id() {
            req = req.header("x-lina-request-id", request_id.to_string());
        }
        let mut response = req.send().await.map_err(|error| ModelError::Retry {
            after: None,
            cause: Cause::Unreachable,
            message: transport(&error, &self.key),
        })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let (status, body) = http_error(&mut response).await;
        let message = diagnostic(status, &body);
        Err(match status {
            // The header is the provider's: a wait past the clock's range names no time.
            429 => ModelError::Retry {
                after,
                cause: Cause::Limit {
                    resets: after.and_then(|a| SystemTime::now().checked_add(a)),
                },
                message,
            },
            408 | 500..=599 => ModelError::Retry {
                after,
                cause: Cause::Unreachable,
                message,
            },
            _ if too_long(status, &body) => ModelError::TooLong { message },
            400..=499 => final_err(Cause::Refused, message),
            _ => final_err(Cause::Unreachable, message),
        })
    }

    /// One GET below the base URL, as JSON, within READ_TIMEOUT.
    pub async fn read(&self, route: &str) -> Result<Value, ModelError> {
        let (path, query) = route
            .split_once('?')
            .map_or((route, None), |(p, q)| (p, Some(q)));
        let mut url = self.below(path);
        url.set_query(query);
        let fail = |what: &str| final_err(Cause::Unreachable, format!("magpie GET {path}: {what}"));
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

    pub async fn complete(&self, request: Request<'_>) -> Result<Completion, ModelError> {
        let session = session_header(request.conversation)?;
        let (started, began) = (SystemTime::now(), Instant::now());
        let sent = Arc::new(AtomicBool::new(false));
        let mut unended = Unended {
            store: self.store.clone(),
            sent: Arc::clone(&sent),
            agent: request.purpose.agent().cloned(),
            purpose: request.purpose.name(),
            turn: request.purpose.turn(),
            key: request.purpose.key(),
            model: request.model.to_owned(),
            choice: request
                .purpose
                .selection()
                .map(|selection| (request.effort.to_owned(), selection.to_owned())),
            started,
            began,
        };
        let label = format!(
            "{} {} {}",
            request.conversation, request.model, request.effort
        );
        let mut first = None;
        let result = match self.open(&request, session, &sent).await {
            Ok(response) => stream::read(response, &self.key, &label, &mut first).await,
            Err(error) => Err(error),
        };
        if !sent.load(Ordering::SeqCst) {
            return result;
        }
        let course = Course {
            started,
            duration: began.elapsed(),
            first_token: first.map(|at| at.duration_since(began)),
            usage: result.as_ref().ok().and_then(|done| done.usage.clone()),
            failed: result.is_err(),
            texts: None,
        };
        // Waited on, so the row is there when the call returns; a caller that stops here leaves the write running.
        let recorded = match unended.settle(course, self.require_recording) {
            Some(written) => matches!(written.await, Ok(true)),
            None => false,
        };
        if self.require_recording && !recorded {
            return Err(final_err(Cause::Store, "could not record review usage"));
        }
        result
    }
}

/// Writes the row of one call this client made, in the agent's scope or, for a call of no agent, the shared one.
async fn write(store: &Store, row: &Row<'_>, course: &Course, required: bool) -> bool {
    let written = match row.agent {
        Some(agent) => {
            store
                .scoped(agent, async |tx| insert(tx, row, course).await)
                .await
        }
        None => {
            // Comparison rows have no request key. Never repeat a write once COMMIT may have run.
            let mut inserted = false;
            let first = store
                .shared(async |tx| {
                    let recorded = insert(tx, row, course).await?;
                    inserted = true;
                    Ok(recorded)
                })
                .await;
            if required && !inserted {
                store.shared(async |tx| insert(tx, row, course).await).await
            } else {
                first
            }
        }
    };
    if let Err(error) = &written {
        eprintln!("lina-core: a model call's row is not written: {error}");
    }
    matches!(written, Ok(Recorded::Written))
}

/// Writes the row of one model call of `model`, whoever made it: this client, the engine for a turn, or a node for a
/// worker run, which may send the same request again.
pub(crate) async fn record(
    transaction: &Transaction<'_>,
    purpose: Purpose<'_>,
    model: &str,
    course: &Course,
    choice: Option<(&str, &str)>,
    cache: Option<CacheRow<'_>>,
) -> Result<Recorded, StoreError> {
    let mut row = Row::of(purpose, model);
    row.choice = choice;
    row.cache = cache;
    insert(transaction, &row, course).await
}

/// Writes the row of one request of a worker run with what it says of its attempt; see [`record`].
pub(crate) async fn record_worker(
    transaction: &Transaction<'_>,
    purpose: Purpose<'_>,
    model: &str,
    course: &Course,
    choice: Option<(&str, &str)>,
    attempt: Attempt<'_>,
) -> Result<Recorded, StoreError> {
    let mut row = Row::of(purpose, model);
    row.choice = choice;
    row.attempt = attempt;
    insert(transaction, &row, course).await
}

async fn insert(
    transaction: &Transaction<'_>,
    row: &Row<'_>,
    course: &Course,
) -> Result<Recorded, StoreError> {
    let run = row.key.map(|key| key.run);
    let request = row.key.and_then(|key| key.request);
    let (effort, selection) = row.choice.unzip();
    let (conversation, evidence) = row.cache.map(|c| (c.conversation, c.evidence)).unzip();
    let failure = row.attempt.failure.map(FailureKind::name);
    let status = row
        .attempt
        .status
        .map(|s| i16::try_from(s).unwrap_or(i16::MAX));
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 20] = [
        &row.agent.map(AgentId::as_str),
        &row.purpose,
        &row.turn,
        &row.model,
        &course.usage,
        &course.started,
        &millis(course.duration),
        &course.first_token.map(millis),
        &course.failed,
        &course.texts,
        &run,
        &request,
        &effort,
        &selection,
        &row.digest,
        &conversation,
        &evidence,
        &row.attempt.response_model,
        &failure,
        &status,
    ];
    if transaction.query_opt(RECORD, &params).await?.is_some() {
        return Ok(Recorded::Written);
    }
    let same = transaction.query_opt(SAME, &params).await?;
    Ok(
        if same.is_some_and(|row| row.get::<_, Option<bool>>(0) == Some(true)) {
            Recorded::Same
        } else {
            Recorded::Differs
        },
    )
}

/// The `usage` a worker's request leaves in its row (lina#113). Each count the gateway gave keeps its gateway name:
/// `prompt_tokens` is the gateway's own prompt total, never a sum of its parts. `total_tokens` adds only counts it gave:
/// the prompt and the output, or without a prompt the cache counts and the output. `missing_tokens` names the counts it
/// left out, a count of zero being a count. A request with no count leaves no usage, or its cost alone.
pub fn usage_object(usage: &Usage) -> Option<Value> {
    let gave = |field: TokenField, count: u64| {
        (usage.measured && usage.provided.contains(&field)).then_some(count)
    };
    let prompt = usage.prompt_tokens.filter(|_| usage.measured);
    let output = gave(TokenField::Output, usage.output);
    let read = gave(TokenField::CacheRead, usage.cache_read);
    let write = gave(TokenField::CacheWrite, usage.cache_write);
    let counts = [
        ("input", prompt),
        ("output", output),
        ("cache_read", read),
        ("cache_write", write),
    ];
    if counts.iter().all(|(_, count)| count.is_none()) {
        return usage.cost.map(|cost| json!({"cost": cost}));
    }
    let total = match prompt {
        Some(prompt) => prompt + output.unwrap_or(0),
        None => [read, write, output].into_iter().flatten().sum(),
    };
    let mut object = Map::new();
    object.insert("total_tokens".into(), json!(total));
    if let Some(prompt) = prompt {
        object.insert("prompt_tokens".into(), json!(prompt));
    }
    if let Some(output) = output {
        object.insert("completion_tokens".into(), json!(output));
    }
    let mut details = Map::new();
    if let Some(read) = read {
        details.insert("cached_tokens".into(), json!(read));
    }
    if let Some(write) = write {
        details.insert("cache_write_tokens".into(), json!(write));
    }
    if !details.is_empty() {
        object.insert("prompt_tokens_details".into(), Value::Object(details));
    }
    let missing: Vec<&str> = counts
        .iter()
        .filter(|(_, count)| count.is_none())
        .map(|(name, _)| *name)
        .collect();
    if !missing.is_empty() {
        object.insert("missing_tokens".into(), json!(missing));
    }
    if let Some(cost) = usage.cost {
        object.insert("cost".into(), json!(cost));
    }
    Some(Value::Object(object))
}

#[derive(Clone)]
pub struct Embedding {
    http: Client,
    endpoint: Url,
    key: String,
    authorization: HeaderValue,
    index: Index,
    outages: Outages,
    /// Where each request's row goes; none for a client that records nothing.
    store: Option<Store>,
}

impl Embedding {
    pub(crate) fn index(&self) -> &Index {
        &self.index
    }

    pub(crate) fn for_index(&self, index: Index) -> Self {
        Self {
            index,
            ..self.clone()
        }
    }

    /// Whether stored text is not sent to `index`: no model is named, or the gateway does not answer with its vectors.
    pub(crate) fn is_stopped(&self, index: &Index) -> bool {
        index.model.is_empty() || self.outages.stops(index)
    }

    /// Whether this index had no usable answer when last asked.
    pub(crate) fn is_out(&self) -> bool {
        self.outages.holds(&self.index)
    }

    /// The local capabilities that cannot be used now.
    pub fn degraded(&self) -> Vec<Degraded> {
        self.outages.degraded()
    }

    /// One vector per text. The previous index sends each text's first [`MAX_TEXT`] characters in one request, as the
    /// release that built it did. The current one cuts nothing: it sends each text in pieces of at most
    /// [`PIECE_CHARS`], requests of at most [`REQUEST_CHARS`], and a text's vector is the mean of its pieces' weighted by
    /// their length. A text with a piece that has no vector has none: the call fails, and no partial vector is kept.
    async fn pieced(
        &self,
        texts: &[String],
        purpose: &EmbedFor,
    ) -> Result<Vec<Vec<f32>>, ModelError> {
        if self.index.width == Width::Previous {
            let cut: Vec<String> = texts
                .iter()
                .map(|text| redact::stored(text).chars().take(MAX_TEXT).collect())
                .collect();
            return self.sent(&cut, purpose).await;
        }
        // Redacted whole, before any split could part a secret from what marks it.
        let pieces: Vec<Vec<String>> = texts
            .iter()
            .map(|text| split(&redact::stored(text), PIECE_CHARS))
            .collect();
        let flat: Vec<String> = pieces.iter().flatten().cloned().collect();
        let mut vectors = Vec::with_capacity(flat.len());
        for request in requests(&flat) {
            match self.sent(request, purpose).await {
                Ok(answered) => vectors.extend(answered),
                Err(ModelError::TooLong { .. }) => {
                    for piece in request {
                        vectors.push(self.piece(piece, purpose).await?);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let mut at = 0;
        Ok(pieces
            .iter()
            .map(|parts| {
                let vector = mean(&vectors[at..at + parts.len()], parts);
                at += parts.len();
                vector
            })
            .collect())
    }

    /// The vector of one piece alone. One the model finds too long is split in two, each half again, until a half
    /// holds [`LEAST_PIECE_CHARS`] or fewer: then the call fails as too long.
    fn piece<'a>(
        &'a self,
        piece: &'a str,
        purpose: &'a EmbedFor,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<f32>, ModelError>> + Send + 'a>> {
        Box::pin(async move {
            match self.sent(&[piece.to_owned()], purpose).await {
                Ok(mut answered) => answered
                    .pop()
                    .ok_or_else(|| final_err(Cause::Unreachable, "magpie answered no vector")),
                Err(ModelError::TooLong { .. }) if piece.chars().count() > LEAST_PIECE_CHARS => {
                    let halves = split(piece, piece.chars().count().div_ceil(2));
                    let mut parts = Vec::with_capacity(halves.len());
                    for half in &halves {
                        parts.push(self.piece(half, purpose).await?);
                    }
                    Ok(mean(&parts, &halves))
                }
                Err(error) => Err(error),
            }
        })
    }

    /// Sends one request of these inputs as they are and writes its row.
    async fn sent(
        &self,
        texts: &[String],
        purpose: &EmbedFor,
    ) -> Result<Vec<Vec<f32>>, ModelError> {
        let (started, began) = (SystemTime::now(), Instant::now());
        let input = match purpose {
            EmbedFor::Index { .. } => Input::Document,
            EmbedFor::Search { .. } => Input::Query,
        };
        let (vectors, usage) = self.fetch(texts, input).await;
        self.outages.note(&self.index, &vectors);
        if let Some(store) = &self.store {
            let course = Course {
                started,
                duration: began.elapsed(),
                first_token: None,
                usage,
                failed: vectors.is_err(),
                texts: Some(i32::try_from(texts.len()).unwrap_or(i32::MAX)),
            };
            write(
                store,
                &Row::of(purpose.purpose(), &self.index.model),
                &course,
                false,
            )
            .await;
        }
        vectors
    }

    /// The vectors at the index's width, or why there are none, and the `usage` object the reply carried.
    async fn fetch(
        &self,
        texts: &[String],
        kind: Input,
    ) -> (Result<Vec<Vec<f32>>, ModelError>, Option<Value>) {
        let mut usage = None;
        let vectors = self.ask(texts, kind, &mut usage).await;
        let vectors = vectors.and_then(|vectors| {
            vectors
                .into_iter()
                .map(|v| matryoshka(v, self.index.width))
                .collect()
        });
        (vectors, usage)
    }

    async fn ask(
        &self,
        input: &[String],
        kind: Input,
        usage: &mut Option<Value>,
    ) -> Result<Vec<Vec<f32>>, ModelError> {
        let fail = |msg| final_err(Cause::Unreachable, msg);
        let texts = input;
        let mut body = json!({"model": self.index.model, "input": input, "encoding_format": "float", "dimensions": self.index.width.values()});
        // The current model encodes a query and a stored text apart; the previous one is asked as it always was.
        if self.index.width == Width::Current {
            body["extra"] = json!({"input_type": kind.name()});
        }
        let mut response = self
            .http
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, self.authorization.clone())
            .timeout(EMBED_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|error| fail(transport(&error, &self.key)))?;
        if !response.status().is_success() {
            let (status, body) = http_error(&mut response).await;
            let message = diagnostic(status, &body);
            if too_long(status, &body) {
                return Err(ModelError::TooLong { message });
            }
            // A 404 is the model; limits or unreachable gateways stay retryable on later passes.
            return Err(final_err(
                if status == 404 {
                    Cause::Refused
                } else {
                    Cause::Unreachable
                },
                message,
            ));
        }
        let mut answer: Embedded = response
            .json()
            .await
            .map_err(|error| fail(transport(&error, &self.key)))?;
        *usage = answer.usage.filter(Value::is_object);
        if let Some(answered) = answer.model.filter(|m| !same_model(&self.index.model, m)) {
            let context = format!(
                "magpie answered with another embedding model than {}",
                self.index.model
            );
            return Err(ModelError::OtherModel {
                message: failure(&context, &answered, &self.key),
            });
        }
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

#[derive(Deserialize)]
struct Embedded {
    data: Vec<Vector>,
    model: Option<String>,
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct Vector {
    index: usize,
    embedding: Vec<f32>,
}

impl Embed for Embedding {
    async fn embed(
        &self,
        texts: &[String],
        purpose: EmbedFor,
    ) -> Result<Vec<Vec<f32>>, ModelError> {
        // On a task of its own: a search its tool limit ends drops this future, and the request it already sent
        // still answers and leaves its row.
        if self.index.model.is_empty() {
            return Err(final_err(
                Cause::Refused,
                "LINA_EMBEDDING_MODEL is not set".to_owned(),
            ));
        }
        let (embedding, texts) = (self.clone(), texts.to_vec());
        tokio::spawn(async move { embedding.pieced(&texts, &purpose).await })
            .await
            .unwrap_or_else(|error| Err(final_err(Cause::Unreachable, error.to_string())))
    }

    fn model(&self) -> &str {
        &self.index.model
    }
}

/// Whether the model a reply names is the one asked for. A gateway leaves its routing prefix out of the reply
/// (docs/research/2190-model-selection-by-role.md), so either name may end the other after a `/`.
fn same_model(asked: &str, answered: &str) -> bool {
    let ends = |long: &str, short: &str| {
        long.strip_suffix(short)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
    };
    answered.is_empty() || ends(asked, answered) || ends(answered, asked)
}

/// What a text of a request is to the model: stored text, or a search for it.
#[derive(Clone, Copy)]
enum Input {
    Document,
    Query,
}

impl Input {
    const fn name(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Query => "query",
        }
    }
}

/// The text in consecutive pieces of at most `most` characters, each ending after a space when one is in its last fifth.
/// Together they are the text, character for character; an empty text is one empty piece.
fn split(text: &str, most: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < chars.len() || pieces.is_empty() {
        let mut end = (start + most).min(chars.len());
        if end < chars.len()
            && let Some(space) = chars[start + most * 4 / 5..end]
                .iter()
                .rposition(|c| c.is_whitespace())
        {
            end = start + most * 4 / 5 + space + 1;
        }
        pieces.push(chars[start..end].iter().collect());
        start = end;
    }
    pieces
}

/// The pieces in consecutive requests of at most [`REQUEST_CHARS`] characters in all; a piece is never larger.
fn requests(pieces: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, piece) in pieces.iter().enumerate() {
        let n = piece.chars().count();
        if i > start && size + n > REQUEST_CHARS {
            out.push(&pieces[start..i]);
            (start, size) = (i, 0);
        }
        size += n;
    }
    if start < pieces.len() {
        out.push(&pieces[start..]);
    }
    out
}

/// The pieces' vectors weighted by their length and L2-normalised again; one piece's vector as it is.
fn mean(vectors: &[Vec<f32>], pieces: &[String]) -> Vec<f32> {
    if let [one] = vectors {
        return one.clone();
    }
    let mut sum = vec![0.0_f32; vectors.first().map_or(0, Vec::len)];
    for (vector, piece) in vectors.iter().zip(pieces) {
        let weight = piece.chars().count().max(1) as f32;
        sum.iter_mut()
            .zip(vector)
            .for_each(|(s, v)| *s += weight * v);
    }
    let norm = sum
        .iter()
        .map(|v| v * v)
        .sum::<f32>()
        .sqrt()
        .max(f32::MIN_POSITIVE);
    sum.iter_mut().for_each(|v| *v /= norm);
    sum
}

/// The vector at the index's width, L2-normalised again. A vector the index does not take is never padded or kept.
fn matryoshka(mut vector: Vec<f32>, width: Width) -> Result<Vec<f32>, ModelError> {
    if !width.takes(vector.len()) {
        return Err(ModelError::Width {
            answered: vector.len(),
            asked: width.values(),
        });
    }
    vector.truncate(width.values());
    // A zero vector stays zero rather than turning into NaN.
    let norm = vector
        .iter()
        .map(|v| v * v)
        .sum::<f32>()
        .sqrt()
        .max(f32::MIN_POSITIVE);
    vector.iter_mut().for_each(|v| *v /= norm);
    Ok(vector)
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

fn diagnostic(status: u16, body: &Value) -> String {
    let cause = match status {
        429 => Cause::Limit { resets: None },
        408 => Cause::Unreachable,
        400..=499 => Cause::Refused,
        _ => Cause::Unreachable,
    };
    crate::talk::failure::answered(status, cause, too_long(status, body), error_message(body))
}

fn too_long(status: u16, body: &Value) -> bool {
    let error = body.get("error").filter(|v| v.is_object()).unwrap_or(body);
    let message = error_message(body).to_lowercase();
    matches!(status, 400 | 413)
        && (error["code"] == "context_length_exceeded"
            || TOO_LONG.iter().any(|w| message.contains(w)))
}

pub(super) fn error_message(body: &Value) -> &str {
    body.get("error").filter(|v| v.is_object()).unwrap_or(body)["message"]
        .as_str()
        .unwrap_or_default()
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
        format!(
            "{context}: {}",
            clean.chars().take(MAX_DETAIL_CHARS).collect::<String>()
        )
    }
}

fn session_header(conversation: &str) -> Result<HeaderValue, ModelError> {
    let invalid = || {
        final_err(
            Cause::Refused,
            "the conversation id is not a valid header value",
        )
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

    fn counted(
        provided: &[TokenField],
        prompt: Option<u64>,
        [input, output, read, write]: [u64; 4],
    ) -> Usage {
        Usage {
            model: "m".into(),
            measured: !provided.is_empty(),
            provided: provided.to_vec(),
            prompt_tokens: prompt,
            input,
            output,
            cache_read: read,
            cache_write: write,
            cost: None,
            started_at: 0,
            duration_ms: 0,
            first_token_ms: None,
            failed: false,
            subagent: false,
            reasoning_effort: None,
            selection: None,
            compaction: false,
            cache: None,
            request: None,
            response_model: None,
            failure: None,
            status: None,
        }
    }

    #[test]
    fn usage_keeps_the_counts_the_gateway_gave_and_adds_only_those() {
        use TokenField::{CacheRead, CacheWrite, Input, Output};
        // A prompt total wins over its parts: they are kept, never added to it again.
        let whole = counted(
            &[Input, Output, CacheRead, CacheWrite],
            Some(4),
            [0, 2, 3, 5],
        );
        assert_eq!(
            usage_object(&whole),
            Some(
                json!({"total_tokens": 6, "prompt_tokens": 4, "completion_tokens": 2,
                "prompt_tokens_details": {"cached_tokens": 3, "cache_write_tokens": 5}})
            )
        );
        // No prompt total: the cache read it gave, and no input made up from the cache miss.
        let read = counted(&[Input, CacheRead], None, [4, 0, 6, 0]);
        assert_eq!(
            usage_object(&read),
            Some(
                json!({"total_tokens": 6, "prompt_tokens_details": {"cached_tokens": 6},
                "missing_tokens": ["input", "output", "cache_write"]})
            )
        );
        // A zero it gave is a count.
        let zero = counted(&[Output], None, [0, 0, 0, 0]);
        assert_eq!(
            usage_object(&zero),
            Some(json!({"total_tokens": 0, "completion_tokens": 0,
                "missing_tokens": ["input", "cache_read", "cache_write"]}))
        );
        // Nothing counted: no usage, or the cost alone.
        assert_eq!(usage_object(&counted(&[], None, [4, 0, 0, 0])), None);
        let priced = Usage {
            cost: Some(0.25),
            ..counted(&[], None, [0, 0, 0, 0])
        };
        assert_eq!(usage_object(&priced), Some(json!({"cost": 0.25})));
    }

    #[test]
    fn session_header_encodes_non_ascii_slugs_and_keeps_ascii() {
        for (input, expected) in [
            ("alice:person:owner", "alice:person:owner"),
            (
                "alice:person:홍길동",
                "alice:person:%ED%99%8D%EA%B8%B8%EB%8F%99",
            ),
            ("나비", "%EB%82%98%EB%B9%84"),
        ] {
            assert_eq!(session_header(input).unwrap().to_str().unwrap(), expected);
        }
        assert_ne!(
            session_header("alice:person:홍길동").unwrap(),
            session_header("나비").unwrap()
        );
        assert!(matches!(
            session_header("bad\r\nid"),
            Err(ModelError::Final {
                cause: Cause::Refused,
                ..
            })
        ));
    }
}
