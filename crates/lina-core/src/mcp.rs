//! The core's MCP client: the servers of `<LINA_HOME>/mcp.json`, started once before the core listens (the seeded web
//! servers by the first new conversation instead), and their tools as entries of each turn's table. A server that fails to start is logged and skipped. A conversation is offered the
//! same tool definitions for as long as the core runs; a server that says its tools changed is listed again for the
//! next new conversation. The values of a server's env and headers never leave the client: every string it logs or
//! hands to the model has them masked. A write-capable tool of an untrusted server, and a call that takes a
//! conversation past its server's spend limit, ask the person before they run. A server may ask the person a form's
//! questions during a call (elicitation). An HTTP server with `auth: "oauth"` is sent the token `lina mcp login` stored,
//! refreshed when the server refuses it.

mod elicit;
mod http;
mod oauth;
mod stdio;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{self, UnboundedSender};
use uuid::Uuid;

use crate::ask::{Question, Questions};
use crate::frames::{Frame, Step};
use crate::redact;
use crate::sources::{Held, Kind, Original};
use crate::tools::{Entry, Needs, Sharing, Tools};

/// The protocol version the client asks for in `initialize`.
const PROTOCOL: &str = "2025-06-18";
/// The notification a server sends when its tool list changed.
const LIST_CHANGED: &str = "notifications/tools/list_changed";
const MAX_NAME: usize = 64;
const HASH_CHARS: usize = 8;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest result in characters the model reads whole; the table saves and shortens a longer one.
const BUDGET: usize = 100_000;
/// The longest arguments in characters an approval shows.
const SHOWN_ARGUMENTS: usize = 1_200;

/// One server of the file. A `command` makes it a stdio server, else a `url` an HTTP one.
#[derive(Deserialize)]
struct Config {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// `"oauth"` sends the stored OAuth token of a `url` server.
    auth: Option<String>,
    /// Seconds a tools/call may take.
    timeout: Option<f64>,
    /// Seconds for start, initialize and tools/list together.
    connect_timeout: Option<f64>,
    // These four are read as values, so a malformed one fails this server rather than the whole file.
    /// `"full"` or `"untrusted"`.
    trust: Option<Value>,
    /// What a call of each tool costs, by name.
    tool_costs: Option<Value>,
    /// The most one conversation may spend on this server before a call asks; 0 for no limit.
    spend_limit: Option<Value>,
    /// The word the costs are counted in.
    cost_unit: Option<Value>,
}

#[derive(Deserialize)]
struct File {
    #[serde(rename = "mcpServers", default)]
    servers: BTreeMap<String, Config>,
}

enum Transport {
    Stdio(stdio::Stdio),
    Http(http::Http),
}

/// Where a transport hands a request the server sends while a call waits, so that call's own future answers it.
type Asked = mpsc::UnboundedSender<Value>;

impl Transport {
    /// Sends one request and waits for its response; each request of the server meanwhile goes to `asked`, or with none
    /// gets [`reply_to`]'s answer.
    async fn request(
        &self,
        method: &str,
        params: Value,
        asked: Option<&Asked>,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(transport) => transport.request(method, params, asked).await,
            Self::Http(transport) => transport.request(method, params, asked).await,
        }
    }

    /// Sends the server the response to one of its requests.
    async fn respond(&self, response: &Value) -> Result<(), String> {
        match self {
            Self::Stdio(transport) => transport.respond(response).await,
            Self::Http(transport) => transport.respond(response).await,
        }
    }

    async fn notify(&self, method: &str) -> Result<(), String> {
        match self {
            Self::Stdio(transport) => transport.notify(method).await,
            Self::Http(transport) => transport.notify(method).await,
        }
    }

    /// The tokens it holds now, which change at a refresh.
    fn secrets(&self) -> Vec<String> {
        match self {
            Self::Stdio(_) => Vec::new(),
            Self::Http(transport) => transport.secrets(),
        }
    }
}

/// A tool as the server listed it.
#[derive(Clone)]
struct Listed {
    name: String,
    description: Option<String>,
    schema: Option<Value>,
    /// True only when the server annotates it `readOnlyHint: true`.
    read_only: bool,
}

/// What one call of a tool costs by the server's own estimate.
struct Cost {
    low: f64,
    high: f64,
    note: Option<String>,
}

/// A server's declared costs and the limit on what one conversation spends on it.
struct Costs {
    tools: BTreeMap<String, Cost>,
    /// None for no limit.
    limit: Option<f64>,
    unit: String,
}

struct Server {
    name: String,
    timeout: Duration,
    /// How long listing its tools again may take.
    connect_timeout: Duration,
    /// Set by the transport when the server says its tools changed; cleared when its new list is taken.
    changed: Arc<AtomicBool>,
    /// The values of its env and headers, longest first, so a secret that holds another is masked whole.
    secrets: Vec<String>,
    transport: Transport,
    /// Whether a write-capable tool asks before it runs.
    untrusted: bool,
    costs: Costs,
    /// What each conversation booked on this server so far, at the top of each cost's range; gone at a restart.
    spent: Mutex<HashMap<Uuid, f64>>,
}

/// A tool with the name the model calls it by.
type Named = (String, Listed);

/// What a call asks the person through: the core's questions, and the conversation and frames of the turn it runs in.
#[derive(Clone)]
struct Asker {
    /// Where the person can also answer by writing.
    conversation: Uuid,
    questions: Arc<Questions>,
    frames: UnboundedSender<Frame>,
    /// Held while a form is asked, so the calls of a turn ask their forms one after another and the person's words
    /// answer the one form open.
    form: Arc<tokio::sync::Mutex<()>>,
}

impl Asker {
    /// Asks a clarify question and waits for the answer; None when the turn's stream is closed, now or while the
    /// question waits, since nobody can see the question then, or when the question limit ran out.
    async fn ask(&self, question: String, choices: Vec<String>) -> Option<String> {
        tokio::select! {
            biased;
            () = self.frames.closed() => None,
            answer = self.questions.clarify(
                self.conversation,
                question,
                choices,
                None,
                &self.frames,
            ) => answer,
        }
    }
}

/// The tools of every server that started, in the file's order, as one conversation is offered them.
type Offer = Vec<(Arc<Server>, Vec<Named>)>;

/// The servers that started, shared by every turn.
pub struct Servers {
    home: PathBuf,
    /// The seeded web servers of the file, not yet connected: the first new conversation connects them, so that
    /// starting the core calls no outside service. Emptied only once they are connected, so a turn stopped while
    /// they connect leaves them to the next. Locked only while `latest` is.
    seeded: tokio::sync::Mutex<Vec<(String, Config)>>,
    /// What each conversation so far was offered at its first turn, kept until the core restarts, so a conversation's
    /// tool definitions never change. Never held across an await: a turn of a conversation that holds an offer does
    /// not wait while a server lists its tools again.
    held: Mutex<HashMap<Uuid, Arc<Offer>>>,
    /// What a new conversation is offered. Held while changed servers list their tools again, so new conversations
    /// that meet there wait for one another.
    latest: tokio::sync::Mutex<Arc<Offer>>,
}

impl Servers {
    /// No server of the home. A voice check uses this unless its switch says to start them.
    pub fn none(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            seeded: tokio::sync::Mutex::new(Vec::new()),
            held: Mutex::default(),
            latest: tokio::sync::Mutex::new(Arc::new(Vec::new())),
        }
    }

    /// Starts every server of the file but the seeded web ones at once and keeps the ones that came up.
    pub async fn start(home: &Path) -> Self {
        let (seeded, configs): (Vec<_>, Vec<_>) = read(&home.join("mcp.json"))
            .into_iter()
            .partition(|(name, config)| {
                config.command.is_none() && crate::web::seeded(name, config.url.as_deref())
            });
        let started = future::join_all(
            configs
                .iter()
                .map(|(name, config)| launch(home, name.clone(), config)),
        )
        .await;
        Self {
            home: home.to_owned(),
            seeded: tokio::sync::Mutex::new(seeded),
            held: Mutex::default(),
            latest: tokio::sync::Mutex::new(Arc::new(named(started.into_iter().flatten()))),
        }
    }

    /// Adds to a turn's table the tools of every live server as the turn's conversation was first offered them, whose
    /// calls ask the person through the turn's frames.
    pub(crate) async fn register(&self, tools: &mut Tools, needs: &Needs<'_>) {
        let offer = self.offer(needs.conversation).await;
        let asker = Asker {
            conversation: needs.conversation,
            questions: Arc::clone(&needs.services.questions),
            frames: needs.frames.clone(),
            form: Arc::default(),
        };
        for (server, listed) in offer.iter() {
            for (name, tool) in listed {
                tools.register(
                    name.clone(),
                    crate::web::guard(
                        &tool.name,
                        entry(server, tool, name, needs.conversation, &asker),
                    ),
                );
            }
        }
    }

    /// The offer this conversation holds; a new conversation holds the latest, made again first when a server said
    /// its tools changed.
    async fn offer(&self, conversation: Uuid) -> Arc<Offer> {
        if let Some(offer) = self.held().get(&conversation) {
            return Arc::clone(offer);
        }
        let mut latest = self.latest.lock().await;
        let mut seeded = self.seeded.lock().await;
        if !seeded.is_empty() {
            let connected = future::join_all(
                seeded
                    .iter()
                    .map(|(name, config)| launch(&self.home, name.clone(), config)),
            )
            .await;
            seeded.clear();
            let mut listed: Vec<_> = latest
                .iter()
                .map(|(server, named)| {
                    let tools = named.iter().map(|(_, tool)| tool.clone()).collect();
                    (Arc::clone(server), tools)
                })
                .chain(connected.into_iter().flatten())
                .collect();
            // The file's order, which names the servers' tools.
            listed.sort_by(|(one, _), (other, _)| one.name.cmp(&other.name));
            *latest = Arc::new(named(listed));
        }
        if latest
            .iter()
            .any(|(server, _)| server.changed.load(Ordering::Relaxed))
        {
            let listed = future::join_all(latest.iter().map(|(server, named)| async move {
                let last = || named.iter().map(|(_, tool)| tool.clone()).collect();
                let Some(notice) = Notice::take(&server.changed) else {
                    return (Arc::clone(server), last(), None);
                };
                match server.list_again(named).await {
                    Some(listed) => (Arc::clone(server), listed, Some(notice)),
                    // The notice drops here, which sets it again.
                    None => (Arc::clone(server), last(), None),
                }
            }))
            .await;
            let mut notices = Vec::new();
            let listed: Vec<_> = listed
                .into_iter()
                .map(|(server, listed, notice)| {
                    notices.extend(notice);
                    (server, listed)
                })
                .collect();
            *latest = Arc::new(named(listed));
            // Spent only now that the lists are taken: a turn dropped while any server still listed spends none.
            notices.into_iter().for_each(Notice::done);
        }
        Arc::clone(
            self.held()
                .entry(conversation)
                .or_insert_with(|| Arc::clone(&latest)),
        )
    }

    fn held(&self) -> MutexGuard<'_, HashMap<Uuid, Arc<Offer>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Connects one server of the file; one that fails is logged and left out.
async fn launch(home: &Path, name: String, config: &Config) -> Option<(Arc<Server>, Vec<Listed>)> {
    let secrets = secrets(config);
    let changed = Arc::new(AtomicBool::new(false));
    let connected = async {
        let costs = costs(config)?;
        let (transport, listed) = connect(home, &name, config, &secrets, &changed).await?;
        Ok::<_, String>((costs, transport, listed))
    };
    match connected.await {
        Ok((costs, transport, listed)) => {
            let server = Server {
                timeout: seconds(config.timeout, DEFAULT_TIMEOUT),
                connect_timeout: seconds(config.connect_timeout, DEFAULT_CONNECT_TIMEOUT),
                changed,
                untrusted: untrusted(&name, config.trust.as_ref()),
                costs,
                spent: Mutex::default(),
                name,
                secrets,
                transport,
            };
            Some((Arc::new(server), listed))
        }
        Err(reason) => {
            eprintln!(
                "lina-core: mcp server '{name}' did not start: {}",
                redact::exact(&secrets, &reason)
            );
            None
        }
    }
}

/// A server's list-changed notice, taken by the listing that answers it: cleared while the list is fetched, and set again
/// when the listing fails or is dropped before its list is taken, so the next new conversation lists again. A notice
/// that comes while the list is fetched stays set.
struct Notice {
    changed: Arc<AtomicBool>,
    taken: bool,
}

impl Notice {
    /// The notice, when one is set.
    fn take(changed: &Arc<AtomicBool>) -> Option<Self> {
        if changed.swap(false, Ordering::Relaxed) {
            Some(Self {
                changed: Arc::clone(changed),
                taken: false,
            })
        } else {
            None
        }
    }

    /// The new list is taken, which spends the notice.
    fn done(mut self) {
        self.taken = true;
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        if !self.taken {
            self.changed.store(true, Ordering::Relaxed);
        }
    }
}

/// Each server's tools with the names the model calls them by, made in the file's order, so the same lists always get
/// the same names.
fn named(listed: impl IntoIterator<Item = (Arc<Server>, Vec<Listed>)>) -> Offer {
    let mut taken = HashSet::new();
    listed
        .into_iter()
        .map(|(server, listed)| {
            let named = listed
                .into_iter()
                .map(|tool| (unique(&mut taken, &server.name, &tool.name), tool))
                .collect();
            (server, named)
        })
        .collect()
}

/// The servers of the file; a missing file has none, and an unreadable or malformed one is logged and has none.
fn read(path: &Path) -> BTreeMap<String, Config> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            eprintln!("lina-core: mcp.json could not be read: {error}");
            return BTreeMap::new();
        }
    };
    // The error names a position only: its text can quote a value of the file.
    serde_json::from_str::<File>(&text).map_or_else(
        |error| {
            eprintln!(
                "lina-core: mcp.json is malformed (line {}, column {}); no mcp servers",
                error.line(),
                error.column()
            );
            BTreeMap::new()
        },
        |file| file.servers,
    )
}

/// Whether a server's `trust` makes it untrusted: only a missing one or `full` does not. A value that is neither is
/// logged once.
fn untrusted(name: &str, trust: Option<&Value>) -> bool {
    let Some(trust) = trust else {
        return false;
    };
    match trust
        .as_str()
        .map(|trust| trust.trim().to_lowercase())
        .as_deref()
    {
        Some("full") => false,
        Some("untrusted") => true,
        _ => {
            eprintln!(
                "lina-core: mcp server '{name}' has trust {trust}, which is neither \"full\" nor \"untrusted\"; it is untrusted"
            );
            true
        }
    }
}

/// The server's `tool_costs`, `spend_limit` and `cost_unit`, or why they are malformed.
fn costs(config: &Config) -> Result<Costs, String> {
    let tools = match &config.tool_costs {
        None => BTreeMap::new(),
        Some(Value::Object(costs)) => costs
            .iter()
            .map(|(tool, cost)| {
                Ok((
                    tool.clone(),
                    cost_of(cost).map_err(|reason| format!("tool_costs.{tool} {reason}"))?,
                ))
            })
            .collect::<Result<_, String>>()?,
        Some(_) => return Err("tool_costs must be an object of tool names".to_owned()),
    };
    let limit = match &config.spend_limit {
        None => None,
        Some(limit) => Some(amount(limit).ok_or("spend_limit must be a number of 0 or more")?)
            .filter(|limit| *limit > 0.0),
    };
    let unit = match &config.cost_unit {
        None => "credits".to_owned(),
        Some(unit) => unit
            .as_str()
            .map(str::trim)
            .filter(|unit| !unit.is_empty())
            .ok_or("cost_unit must be a word")?
            .to_owned(),
    };
    Ok(Costs { tools, limit, unit })
}

/// One tool's cost: a number, `[low, high]`, or `{"credits": either, "note": "..."}`.
fn cost_of(cost: &Value) -> Result<Cost, &'static str> {
    const SHAPE: &str = "must be a number, [low, high] or {\"credits\": ..., \"note\": \"...\"}";
    let (credits, note) = match cost {
        Value::Object(cost) => {
            if cost.keys().any(|key| key != "credits" && key != "note") {
                return Err(SHAPE);
            }
            let note = match cost.get("note") {
                None => None,
                Some(note) => Some(note.as_str().ok_or(SHAPE)?.trim().to_owned()),
            };
            (
                cost.get("credits").ok_or(SHAPE)?,
                note.filter(|note| !note.is_empty()),
            )
        }
        cost => (cost, None),
    };
    let (low, high) = match credits {
        Value::Array(range) if range.len() == 2 => (
            amount(&range[0]).ok_or(SHAPE)?,
            amount(&range[1]).ok_or(SHAPE)?,
        ),
        credits => {
            let credits = amount(credits).ok_or(SHAPE)?;
            (credits, credits)
        }
    };
    if low > high {
        return Err("must be [low, high] with low no more than high");
    }
    Ok(Cost { low, high, note })
}

/// A number of 0 or more.
fn amount(value: &Value) -> Option<f64> {
    value.as_f64().filter(|amount| *amount >= 0.0)
}

fn seconds(value: Option<f64>, default: Duration) -> Duration {
    value
        .and_then(|value| Duration::try_from_secs_f64(value).ok())
        .unwrap_or(default)
}

/// The non-empty values of a server's env and headers, longest first.
fn secrets(config: &Config) -> Vec<String> {
    let mut secrets: Vec<String> = config
        .env
        .values()
        .chain(config.headers.values())
        .filter(|value| !value.is_empty())
        .cloned()
        .collect();
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    secrets
}

fn mask_value(secrets: &[String], value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact::exact(secrets, &text)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| mask_value(secrets, item))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, mask_value(secrets, item)))
                .collect(),
        ),
        other => other,
    }
}

/// Starts the server and lists its tools, all within its connect timeout. Dropping the transport on a failure ends a
/// stdio child. The transport sets `changed` when the server says its tools changed.
async fn connect(
    home: &Path,
    name: &str,
    config: &Config,
    secrets: &[String],
    changed: &Arc<AtomicBool>,
) -> Result<(Transport, Vec<Listed>), String> {
    let transport = match (&config.command, &config.url) {
        (Some(command), _) => Transport::Stdio(stdio::Stdio::spawn(
            name,
            command,
            &config.args,
            &config.env,
            secrets,
            Arc::clone(changed),
        )?),
        (None, Some(url)) => {
            let sign_in = config
                .auth
                .as_deref()
                .is_some_and(|auth| auth.trim().eq_ignore_ascii_case("oauth"))
                .then(|| oauth::OAuth::load(home, name, url))
                .transpose()?;
            Transport::Http(http::Http::new(
                url,
                &config.headers,
                sign_in,
                Arc::clone(changed),
            )?)
        }
        (None, None) => return Err("it needs a command or a url".to_owned()),
    };
    let limit = seconds(config.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
    let listed = tokio::time::timeout(limit, handshake(&transport))
        .await
        .map_err(|_| format!("no answer within {}s", limit.as_secs_f64()))??;
    Ok((transport, listed))
}

/// initialize, the initialized notification, then the server's tools.
async fn handshake(transport: &Transport) -> Result<Vec<Listed>, String> {
    let params = json!({
        "protocolVersion": PROTOCOL,
        "capabilities": {"elicitation": {}},
        "clientInfo": {"name": "lina-core", "version": env!("CARGO_PKG_VERSION")},
    });
    transport.request("initialize", params, None).await?;
    transport.notify("notifications/initialized").await?;
    list(transport).await
}

/// Every page of tools/list.
async fn list(transport: &Transport) -> Result<Vec<Listed>, String> {
    let mut listed = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        let page = transport.request("tools/list", params, None).await?;
        let tools = page["tools"]
            .as_array()
            .ok_or("tools/list answered without tools")?;
        listed.extend(tools.iter().filter_map(listed_tool));
        cursor = page["nextCursor"]
            .as_str()
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            return Ok(listed);
        }
    }
}

/// A tool of a tools/list page, or None for one without a name.
fn listed_tool(tool: &Value) -> Option<Listed> {
    Some(Listed {
        name: tool["name"].as_str()?.to_owned(),
        description: tool["description"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        schema: tool
            .get("inputSchema")
            .filter(|schema| schema.is_object())
            .cloned(),
        read_only: tool["annotations"]["readOnlyHint"].as_bool() == Some(true),
    })
}

/// `mcp__<server>__<tool>`, each part cut to `[A-Za-z0-9_]`; a name over 64 characters keeps its first 55 and a hash
/// of the whole, so it stays the same across runs.
fn tool_name(server: &str, tool: &str) -> String {
    let clean = |part: &str| -> String {
        part.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    if name.len() <= MAX_NAME {
        return name;
    }
    let hash = hex(&Sha256::digest(name.as_bytes()));
    format!(
        "{}_{}",
        &name[..MAX_NAME - HASH_CHARS - 1],
        &hash[..HASH_CHARS]
    )
}

/// The tool's name, or, when an earlier tool took it (`get-item` beside `get_item`), a name hashed from the server and
/// tool as they were listed, so neither replaces the other.
fn unique(taken: &mut HashSet<String>, server: &str, tool: &str) -> String {
    let name = tool_name(server, tool);
    let name = if taken.contains(&name) {
        let hash = hex(&Sha256::digest(format!("{server}\0{tool}").as_bytes()));
        let keep = name.len().min(MAX_NAME - HASH_CHARS - 1);
        format!("{}_{}", &name[..keep], &hash[..HASH_CHARS])
    } else {
        name
    };
    taken.insert(name.clone());
    name
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The tool's entry, which the model calls `called` and its server lists as `tool.name`.
fn entry(
    server: &Arc<Server>,
    tool: &Listed,
    called: &str,
    conversation: Uuid,
    asker: &Asker,
) -> Entry {
    let (server, name, asker) = (Arc::clone(server), tool.name.clone(), asker.clone());
    let called = called.to_owned();
    let (gate, gated, read_only) = (Arc::clone(&server), name.clone(), tool.read_only);
    Entry {
        description: tool
            .description
            .clone()
            .unwrap_or_else(|| format!("MCP tool {} from {}", tool.name, server.name)),
        parameters: tool
            .schema
            .clone()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
        step: Step::Other,
        preview: Box::new(|_| String::new()),
        // The server may have an effect, and nothing says what it touches.
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: true,
        }),
        budget: Some(BUDGET),
        ask: Box::new(move |arguments| gate.question(&gated, read_only, conversation, arguments)),
        body: Box::new(move |arguments, _, _, _| {
            let (server, name, asker) = (Arc::clone(&server), name.clone(), asker.clone());
            let (called, address) = (called.clone(), crate::web::fetched(&name, &arguments));
            Box::pin(async move {
                let mut result = server.call(&name, arguments, &asker).await;
                leave_original(&mut result, address, &called);
                result
            })
        }),
    }
}

/// Leaves what the server answered as the original the call read: a page when the call fetched addresses, else the
/// tool's result. The text is the one the model reads, not its JSON; a result with no text keeps its structured content.
fn leave_original(result: &mut Value, address: Option<String>, called: &str) {
    let text = match result["result"].as_str().filter(|text| !text.is_empty()) {
        Some(text) => text.to_owned(),
        None => match result.get("structuredContent") {
            Some(structured) => structured.to_string(),
            None => return,
        },
    };
    let (kind, origin) = match address {
        Some(address) => (Kind::WebPage, address),
        None => (Kind::ToolResult, called.to_owned()),
    };
    let held = Held::text(text);
    Original { kind, origin, held }.leave(result);
}

impl Server {
    /// What it masks, longest first: the values of its env and headers, and the tokens its transport holds now.
    fn secrets_now(&self) -> Vec<String> {
        let mut secrets = self.transport.secrets();
        secrets.extend(self.secrets.iter().cloned());
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        secrets
    }

    /// The server's tools listed again, within its connect timeout, with what changed logged; None, logged, when they
    /// could not be.
    async fn list_again(&self, last: &[Named]) -> Option<Vec<Listed>> {
        let listed = tokio::time::timeout(self.connect_timeout, list(&self.transport))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "no answer within {}s",
                    self.connect_timeout.as_secs_f64()
                ))
            });
        let listed = match listed {
            Ok(listed) => listed,
            Err(reason) => {
                eprintln!(
                    "lina-core: mcp server '{}' could not list its tools again: {}",
                    self.name,
                    redact::exact(&self.secrets_now(), &reason)
                );
                return None;
            }
        };
        let before: Vec<&str> = last.iter().map(|(_, tool)| tool.name.as_str()).collect();
        let after: Vec<&str> = listed.iter().map(|tool| tool.name.as_str()).collect();
        // A list that kept its names changed only descriptions or schemas, and the line says no more.
        let changes: String = [("added", &after, &before), ("removed", &before, &after)]
            .into_iter()
            .filter_map(|(word, these, others)| {
                let names: Vec<&str> = these
                    .iter()
                    .copied()
                    .filter(|name| !others.contains(name))
                    .collect();
                (!names.is_empty()).then(|| format!("{word} {}", names.join(", ")))
            })
            .fold(String::new(), |line, part| {
                let joint = if line.is_empty() { ": " } else { "; " };
                format!("{line}{joint}{part}")
            });
        eprintln!(
            "lina-core: mcp server '{}' changed its tools{}",
            self.name,
            redact::exact(&self.secrets_now(), &changes)
        );
        Some(listed)
    }

    /// The approval a call of this tool needs before it runs, if any: a write-capable tool of an untrusted server needs
    /// one, and so does a call that takes the conversation past the spend limit. A call with a declared cost is booked
    /// here, as it is asked about, whatever the answer.
    fn question(
        &self,
        tool: &str,
        read_only: bool,
        conversation: Uuid,
        arguments: &Value,
    ) -> Option<Question> {
        let gated = self.untrusted && !read_only;
        // The cost with what the conversation used before it.
        let booked = self.costs.tools.get(tool).map(|cost| {
            let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
            let tally = spent.entry(conversation).or_default();
            let used = *tally;
            *tally += cost.high;
            (cost, used)
        });
        let over = booked
            .zip(self.costs.limit)
            .is_some_and(|((cost, used), limit)| used + cost.high > limit);
        if !gated && !over {
            return None;
        }
        let mut summary = if gated {
            format!(
                "MCP tool '{tool}' on untrusted server '{}' wants to run. It is write-capable (no readOnlyHint=true \
                 annotation) and may change something outside LINA.",
                self.name
            )
        } else {
            format!(
                "MCP tool '{tool}' on server '{}' would take this conversation past its spend limit.",
                self.name
            )
        };
        if let Some((cost, used)) = booked {
            summary.push(' ');
            summary.push_str(&self.cost_lines(cost, used));
        }
        if gated
            && arguments
                .as_object()
                .is_some_and(|arguments| !arguments.is_empty())
        {
            let pretty =
                serde_json::to_string_pretty(arguments).expect("a JSON value always serializes");
            summary.push_str("\n\nArguments:\n");
            summary.extend(pretty.chars().take(SHOWN_ARGUMENTS));
            if pretty.chars().nth(SHOWN_ARGUMENTS).is_some() {
                summary.push_str("\n... [arguments truncated]");
            }
        }
        let secrets = self.secrets_now();
        Some(Question::Approval {
            target: redact::exact(&secrets, &format!("MCP server '{}'", self.name)),
            summary: redact::exact(&secrets, &summary),
            code: None,
            data: None,
        })
    }

    /// What a call costs, and, with a limit, what the conversation used on this server before it.
    fn cost_lines(&self, cost: &Cost, used: f64) -> String {
        let unit = &self.costs.unit;
        let mut lines = if cost.low == cost.high {
            format!("Costs about {} {unit}", cost.high)
        } else {
            format!("Costs {}-{} {unit}", cost.low, cost.high)
        };
        if let Some(note) = &cost.note {
            lines.push_str(&format!(" ({note})"));
        }
        lines.push('.');
        if let Some(limit) = self.costs.limit {
            lines.push_str(&format!(
                " This conversation has used about {used} {unit} on '{}' (limit {limit} {unit}).",
                self.name
            ));
        }
        lines
    }

    /// The result object of one tools/call; a failure of any kind is an "error" the model reads, and the turn goes on.
    /// The server may ask the client things while the call runs; the call's timer moves later by the time each answer
    /// took, so only the person's time does not count against the call. Sending the answer back is bounded by the
    /// timeout on its own.
    async fn call(&self, tool: &str, arguments: Value, asker: &Asker) -> Value {
        let params = json!({"name": tool, "arguments": arguments});
        let (asked, mut requests) = mpsc::unbounded_channel();
        let response = self.transport.request("tools/call", params, Some(&asked));
        let timer = tokio::time::sleep(self.timeout);
        tokio::pin!(response, timer);
        let timed_out = || format!("the call timed out after {}s", self.timeout.as_secs_f64());
        let answer = loop {
            // In this order: once the deadline has passed, a request the server queued does not win over it.
            tokio::select! {
                biased;
                answer = &mut response => break answer,
                () = &mut timer => break Err(timed_out()),
                Some(request) = requests.recv() => {
                    let asked = tokio::time::Instant::now();
                    let reply = self.answer(&request, asker).await;
                    let waited = asked.elapsed();
                    match tokio::time::timeout(self.timeout, self.transport.respond(&reply)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(reason)) => break Err(reason),
                        Err(_) => break Err(timed_out()),
                    }
                    let deadline = timer.deadline() + waited;
                    timer.as_mut().reset(deadline);
                }
            }
        };
        match answer {
            Ok(result) => mask_value(&self.secrets_now(), outcome_of(&result)),
            Err(reason) => json!({"error": redact::exact(
                &self.secrets_now(),
                &format!("mcp server '{}': {reason}", self.name),
            )}),
        }
    }

    /// The response to a request the server sent during a call: an elicitation is put to the person, anything else is
    /// [`reply_to`]'s.
    async fn answer(&self, request: &Value, asker: &Asker) -> Value {
        if request["method"] != "elicitation/create" {
            return reply_to(request).expect("only requests of the server are handed to a call");
        }
        let result = self.elicit(&request["params"], asker).await;
        json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
    }

    /// The person's answer to an elicitation, asked one property at a time. Only a form is asked; a form with no
    /// property asks whether to accept. Any answer that does not fit, and a question nobody can see, decline.
    async fn elicit(&self, params: &Value, asker: &Asker) -> Value {
        let decline = json!({"action": "decline"});
        match params["mode"].as_str() {
            None | Some("form") => {}
            Some(mode) => {
                eprintln!(
                    "lina-core: mcp server '{}' asked for a {}-mode elicitation, which is declined",
                    self.name,
                    redact::exact(&self.secrets_now(), mode)
                );
                return decline;
            }
        }
        // The wait for another call's form runs inside `answer`, so this call's deadline moves by it.
        let _open = asker.form.lock().await;
        let fields = elicit::fields(params);
        let mut content = Map::new();
        if fields.is_empty() {
            let message = params["message"].as_str().unwrap_or_default();
            let choices = vec!["accept".to_owned(), "decline".to_owned()];
            let answer = asker
                .ask(redact::exact(&self.secrets_now(), message), choices)
                .await;
            if answer.as_deref().map(str::trim) != Some("accept") {
                return decline;
            }
        }
        for field in fields {
            let secrets = self.secrets_now();
            let hide = |text: &str| redact::exact(&secrets, text);
            let Some(answer) = asker.ask(hide(&field.question), field.shown(hide)).await else {
                return decline;
            };
            match field
                .picked(&answer, hide)
                .and_then(|answer| field.value(&answer))
            {
                Ok(Some(value)) => {
                    content.insert(field.name, value);
                }
                Ok(None) => {}
                Err(elicit::Unfit) => return decline,
            }
        }
        json!({"action": "accept", "content": content})
    }
}

/// Hands a request of the server to the call that waits, if any; the request comes back when no call took it.
fn hand(asked: Option<&Asked>, request: Value) -> Option<Value> {
    match asked {
        Some(asked) => asked.send(request).err().map(|refused| refused.0),
        None => Some(request),
    }
}

/// What the model reads of a tools/call result: its text parts, embedded resources' text and resource links joined,
/// and its image blocks as data URLs in `images`; an error when the server says so.
fn outcome_of(result: &Value) -> Value {
    let blocks = || result["content"].as_array().into_iter().flatten();
    let text = blocks()
        .filter_map(|part| match part["type"].as_str() {
            Some("text") => part["text"].as_str().map(str::to_owned),
            // An embedded resource's text is the tool's answer as much as a text part is.
            Some("resource") => part["resource"]["text"].as_str().map(str::to_owned),
            Some("resource_link") => link(part),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    if result["isError"].as_bool() == Some(true) {
        let text = if text.is_empty() {
            "the tool failed".to_owned()
        } else {
            text
        };
        return json!({"error": text});
    }
    let mut outcome = json!({"result": text});
    if let Some(structured) = result.get("structuredContent") {
        outcome["structuredContent"] = structured.clone();
    }
    let images: Vec<String> = blocks()
        .filter(|part| part["type"] == "image")
        .filter_map(|part| {
            Some(format!(
                "data:{};base64,{}",
                part["mimeType"].as_str()?,
                part["data"].as_str()?
            ))
        })
        .collect();
    if !images.is_empty() {
        outcome["images"] = json!(images);
    }
    outcome
}

/// A resource link as a line the model reads, so it can name or fetch what the tool made.
fn link(part: &Value) -> Option<String> {
    let uri = part["uri"].as_str()?;
    let mut line = format!("[MCP resource link: uri={uri}");
    for field in ["name", "mimeType"] {
        if let Some(value) = part[field].as_str().filter(|value| !value.is_empty()) {
            line.push_str(&format!(", {field}={value}"));
        }
    }
    line.push(']');
    Some(line)
}

/// The client's reply to a request of the server that no call takes, or None for a message that is not a request. A
/// ping is answered, as the protocol asks of either side; any other method is refused as not supported.
fn reply_to(message: &Value) -> Option<Value> {
    let method = message["method"].as_str()?;
    let id = message.get("id").filter(|id| !id.is_null())?;
    Some(if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}})
    } else {
        json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": format!("{method} is not supported")}})
    })
}

/// Whether a JSON-RPC message answers a request rather than asking one or announcing.
fn is_response(message: &Value) -> bool {
    message.get("method").is_none()
        && !message["id"].is_null()
        && (message.get("result").is_some() || message.get("error").is_some())
}

/// The result of a response, or its error's message.
fn outcome(response: &Value) -> Result<Value, String> {
    match response.get("error") {
        Some(error) => Err(error["message"].as_str().map_or_else(
            || "the server answered with an error".to_owned(),
            str::to_owned,
        )),
        None => Ok(response["result"].clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_over_the_limit_is_cut_with_a_stable_hash() {
        let tool = "t".repeat(80);
        let name = tool_name("my-server", &tool);

        assert_eq!(name.len(), MAX_NAME);
        assert!(name.starts_with("mcp__my_server__ttt"));
        assert_eq!(name, tool_name("my-server", &tool));
        assert_ne!(name, tool_name("my-server", &format!("{tool}x")));
        assert_eq!(tool_name("a.b", "c d"), "mcp__a_b__c_d");
    }

    #[test]
    fn tools_whose_names_clean_to_the_same_name_keep_distinct_names() {
        let mut taken = HashSet::new();

        let first = unique(&mut taken, "s", "get-item");
        let second = unique(&mut taken, "s", "get_item");

        assert_eq!(first, "mcp__s__get_item");
        assert_ne!(second, first);
        assert!(second.starts_with("mcp__s__get_item_") && second.len() <= MAX_NAME);
    }

    #[test]
    fn embedded_resources_and_resource_links_are_read_like_text_parts() {
        let result = json!({"content": [
            {"type": "text", "text": "summary"},
            {"type": "resource", "resource": {"uri": "mem://report", "text": "report contents"}},
            {"type": "resource_link", "uri": "https://example.test/r.csv", "name": "r.csv", "mimeType": "text/csv"},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        ]});

        assert_eq!(
            outcome_of(&result),
            json!({
                "result": "summary\nreport contents\n[MCP resource link: uri=https://example.test/r.csv, name=r.csv, mimeType=text/csv]",
                "images": ["data:image/png;base64,AAAA"],
            })
        );
    }

    #[test]
    fn only_a_read_only_hint_of_true_makes_a_tool_read_only() {
        let hinted = |hint: Value| {
            listed_tool(&json!({"name": "t", "annotations": {"readOnlyHint": hint}}))
                .unwrap()
                .read_only
        };

        assert!(hinted(json!(true)));
        assert!(!hinted(json!("yes")));
        assert!(!hinted(json!(false)));
        assert!(!listed_tool(&json!({"name": "t"})).unwrap().read_only);
    }

    #[test]
    fn a_ping_of_the_server_is_answered_and_other_requests_are_refused() {
        let ping = json!({"jsonrpc": "2.0", "id": 7, "method": "ping"});
        let sample = json!({"jsonrpc": "2.0", "id": "s", "method": "sampling/createMessage"});
        let note = json!({"jsonrpc": "2.0", "method": "notifications/progress"});

        assert_eq!(
            reply_to(&ping),
            Some(json!({"jsonrpc": "2.0", "id": 7, "result": {}}))
        );
        assert_eq!(reply_to(&sample).unwrap()["error"]["code"], -32601);
        assert_eq!(reply_to(&note), None);
    }

    #[test]
    fn a_list_changed_notice_is_spent_only_when_its_list_is_taken() {
        let changed = Arc::new(AtomicBool::new(true));

        let failed = Notice::take(&changed).unwrap();
        drop(failed);
        assert!(
            changed.load(Ordering::Relaxed),
            "a dropped listing keeps the notice"
        );

        Notice::take(&changed).unwrap().done();
        assert!(!changed.load(Ordering::Relaxed), "a taken list spends it");
        assert!(Notice::take(&changed).is_none());
        assert!(!changed.load(Ordering::Relaxed));

        changed.store(true, Ordering::Relaxed);
        let notice = Notice::take(&changed).unwrap();
        changed.store(true, Ordering::Relaxed);
        notice.done();
        assert!(
            changed.load(Ordering::Relaxed),
            "a notice during the fetch stays set"
        );
    }

    #[test]
    fn every_secret_is_masked_in_nested_values() {
        let secrets = vec!["Bearer abc".to_owned(), "abc".to_owned()];

        let masked = mask_value(&secrets, json!({"a": ["x abc"], "n": 1}));
        let secret = redact::SECRET;
        assert_eq!(masked, json!({"a": [format!("x {secret}")], "n": 1}));
    }
}
