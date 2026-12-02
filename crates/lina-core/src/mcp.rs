//! The core's MCP client: the servers of `<LINA_HOME>/mcp.json`, started once before the core listens (the seeded web
//! servers on the first turn instead), and their tools as entries of each turn's table. A server that fails to start is
//! logged and skipped, so the tool definitions of a conversation never change while it runs. The values of a server's
//! env and headers never leave the client: every string it logs or hands to the model has them masked.

mod http;
mod stdio;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

use crate::tools::{Entry, Sharing, Tools};

/// The protocol version the client asks for in `initialize`.
const PROTOCOL: &str = "2025-06-18";
const SECRET: &str = "«redacted-secret»";
const MAX_NAME: usize = 64;
const HASH_CHARS: usize = 8;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest result in characters the model reads whole; the table saves and shortens a longer one.
const BUDGET: usize = 100_000;

/// One server of the file. A `command` makes it a stdio server, else a `url` an HTTP one.
#[derive(Clone, Deserialize)]
struct Config {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// Seconds a tools/call may take.
    timeout: Option<f64>,
    /// Seconds for start, initialize and tools/list together.
    connect_timeout: Option<f64>,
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

impl Transport {
    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Stdio(transport) => transport.request(method, params).await,
            Self::Http(transport) => transport.request(method, params).await,
        }
    }

    async fn notify(&self, method: &str) -> Result<(), String> {
        match self {
            Self::Stdio(transport) => transport.notify(method).await,
            Self::Http(transport) => transport.notify(method).await,
        }
    }
}

/// A tool as the server listed it.
#[derive(Clone)]
struct Listed {
    name: String,
    description: Option<String>,
    schema: Option<Value>,
}

struct Server {
    name: String,
    timeout: Duration,
    /// Longest first, so a secret that holds another is masked whole.
    secrets: Vec<String>,
    transport: Transport,
}

/// A tool with the name the model calls it by.
type Named = (String, Listed);

/// A server of the file, in its place: started before the core listened (`None` when it did not come up), or one of the
/// seeded web servers, which is connected on first use so that starting the core calls no outside service.
enum Slot {
    Started(Option<(Arc<Server>, Vec<Listed>)>),
    Seeded(String, Config),
}

/// The servers of the file, shared by every turn.
pub struct Servers {
    slots: Vec<Slot>,
    /// Every server that came up with its tools named, set by the first turn.
    live: OnceCell<Vec<(Arc<Server>, Vec<Named>)>>,
}

impl Servers {
    /// Starts every server of the file but the seeded web ones at once.
    pub async fn start(home: &Path) -> Self {
        let configs = read(&home.join("mcp.json"));
        let slots = future::join_all(configs.into_iter().map(|(name, config)| async move {
            if config.command.is_none() && crate::web::seeded(&name, config.url.as_deref()) {
                Slot::Seeded(name, config)
            } else {
                Slot::Started(launch(name, config).await)
            }
        }))
        .await;
        Self {
            slots,
            live: OnceCell::new(),
        }
    }

    /// Adds the tools of every live server to a turn's table; the first turn connects the seeded servers.
    pub(crate) async fn register(&self, tools: &mut Tools) {
        for (server, listed) in self.live().await {
            for (name, tool) in listed {
                tools.register(
                    name.clone(),
                    crate::web::guard(&tool.name, entry(server, tool)),
                );
            }
        }
    }

    async fn live(&self) -> &[(Arc<Server>, Vec<Named>)] {
        self.live
            .get_or_init(async || {
                let started = future::join_all(self.slots.iter().map(async |slot| match slot {
                    Slot::Started(started) => started.clone(),
                    Slot::Seeded(name, config) => launch(name.clone(), config.clone()).await,
                }))
                .await;
                // Named once, in the file's order, so every turn offers the same names.
                let mut taken = HashSet::new();
                started
                    .into_iter()
                    .flatten()
                    .map(|(server, listed)| {
                        let named = listed
                            .into_iter()
                            .map(|tool| (unique(&mut taken, &server.name, &tool.name), tool))
                            .collect();
                        (server, named)
                    })
                    .collect()
            })
            .await
    }
}

/// Connects one server of the file; one that fails is logged and left out.
async fn launch(name: String, config: Config) -> Option<(Arc<Server>, Vec<Listed>)> {
    let secrets = secrets(&config);
    match connect(&name, &config, &secrets).await {
        Ok((transport, listed)) => {
            let server = Server {
                timeout: seconds(config.timeout, DEFAULT_TIMEOUT),
                name,
                secrets,
                transport,
            };
            Some((Arc::new(server), listed))
        }
        Err(reason) => {
            eprintln!(
                "lina-core: mcp server '{name}' did not start: {}",
                mask(&secrets, &reason)
            );
            None
        }
    }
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

fn mask(secrets: &[String], text: &str) -> String {
    secrets
        .iter()
        .fold(text.to_owned(), |text, secret| text.replace(secret, SECRET))
}

fn mask_value(secrets: &[String], value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask(secrets, &text)),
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
/// stdio child.
async fn connect(
    name: &str,
    config: &Config,
    secrets: &[String],
) -> Result<(Transport, Vec<Listed>), String> {
    let transport = match (&config.command, &config.url) {
        (Some(command), _) => Transport::Stdio(stdio::Stdio::spawn(
            name,
            command,
            &config.args,
            &config.env,
            secrets,
        )?),
        (None, Some(url)) => Transport::Http(http::Http::new(url, &config.headers)?),
        (None, None) => return Err("it needs a command or a url".to_owned()),
    };
    let limit = seconds(config.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
    let listed = tokio::time::timeout(limit, handshake(&transport))
        .await
        .map_err(|_| format!("no answer within {}s", limit.as_secs_f64()))??;
    Ok((transport, listed))
}

/// initialize, the initialized notification, then every page of tools/list.
async fn handshake(transport: &Transport) -> Result<Vec<Listed>, String> {
    let params = json!({
        "protocolVersion": PROTOCOL,
        "capabilities": {},
        "clientInfo": {"name": "lina-core", "version": env!("CARGO_PKG_VERSION")},
    });
    transport.request("initialize", params).await?;
    transport.notify("notifications/initialized").await?;
    let mut listed = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        let page = transport.request("tools/list", params).await?;
        let tools = page["tools"]
            .as_array()
            .ok_or("tools/list answered without tools")?;
        for tool in tools {
            let Some(name) = tool["name"].as_str() else {
                continue;
            };
            listed.push(Listed {
                name: name.to_owned(),
                description: tool["description"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
                schema: tool
                    .get("inputSchema")
                    .filter(|schema| schema.is_object())
                    .cloned(),
            });
        }
        cursor = page["nextCursor"]
            .as_str()
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            return Ok(listed);
        }
    }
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

fn entry(server: &Arc<Server>, tool: &Listed) -> Entry {
    let (server, name) = (Arc::clone(server), tool.name.clone());
    Entry {
        description: tool
            .description
            .clone()
            .unwrap_or_else(|| format!("MCP tool {} from {}", tool.name, server.name)),
        parameters: tool
            .schema
            .clone()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
        preview: Box::new(|_| String::new()),
        // The server may have an effect, and nothing says what it touches.
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: true,
        }),
        budget: Some(BUDGET),
        // The trust gate that asks before an untrusted server's call runs is lina#1252.
        ask: Box::new(|_| None),
        body: Box::new(move |arguments, _, _| {
            let (server, name) = (Arc::clone(&server), name.clone());
            Box::pin(async move { server.call(&name, arguments).await })
        }),
    }
}

impl Server {
    /// The result object of one tools/call; a failure of any kind is an "error" the model reads, and the turn goes on.
    async fn call(&self, tool: &str, arguments: Value) -> Value {
        let params = json!({"name": tool, "arguments": arguments});
        let answer =
            tokio::time::timeout(self.timeout, self.transport.request("tools/call", params))
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "the call timed out after {}s",
                        self.timeout.as_secs_f64()
                    ))
                });
        match answer {
            Ok(result) => mask_value(&self.secrets, outcome_of(&result)),
            Err(reason) => json!({"error": mask(
                &self.secrets,
                &format!("mcp server '{}': {reason}", self.name),
            )}),
        }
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

/// The client's reply to a request of the server, or None for a message that is not one. A ping is answered, as the
/// protocol asks of either side; anything else is "method not found", as the client offers no capability.
fn reply_to(message: &Value) -> Option<Value> {
    let method = message["method"].as_str()?;
    let id = message.get("id").filter(|id| !id.is_null())?;
    Some(if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}})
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
    fn every_secret_is_masked_in_text_and_in_nested_values() {
        let secrets = vec!["Bearer abc".to_owned(), "abc".to_owned()];

        assert_eq!(
            mask(&secrets, "sent Bearer abc and abc"),
            format!("sent {SECRET} and {SECRET}")
        );
        let masked = mask_value(&secrets, json!({"a": ["x abc"], "n": 1}));
        assert_eq!(masked, json!({"a": [format!("x {SECRET}")], "n": 1}));
        assert_eq!(mask(&[], "abc"), "abc");
    }
}
