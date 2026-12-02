//! Web search and page extract (lina#1218): a local stub of Exa's MCP endpoint as the server `exa` of
//! `<LINA_HOME>/mcp.json`, its tools called through the talk route.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::mcp::{
    call, content, core, home, offered, parsed, post_raw, read_request, respond, stop,
};
use super::{Frame, alpha, data, frames, send, turns};

const SEARCH: &str = "mcp__exa__web_search_exa";
const FETCH: &str = "mcp__exa__web_fetch_exa";

/// The `(tool, arguments)` of each `tools/call` a server got.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// Exa's MCP endpoint on a local port: Streamable HTTP, its two tools, each answering with text that names it.
struct Exa {
    address: SocketAddr,
    calls: Calls,
}

impl Exa {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Calls::default();
        let seen = Arc::clone(&calls);
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let seen = Arc::clone(&seen);
                thread::spawn(move || connection(socket, &seen));
            }
        });
        Self { address, calls }
    }

    /// The mcp.json servers that name this stub.
    fn servers(&self) -> Value {
        json!({"exa": {"url": format!("http://{}/mcp", self.address)}})
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

/// The requests of one connection, until the client closes it.
fn connection(socket: TcpStream, calls: &Mutex<Vec<(String, Value)>>) {
    let mut reader = BufReader::new(socket);
    while let Some((method, _, _, body)) = read_request(&mut reader) {
        let socket = reader.get_mut();
        if method != "POST" {
            respond(socket, 405, "text/plain", &[], "");
            continue;
        }
        let message: Value = serde_json::from_slice(&body).unwrap_or_default();
        // A notification has no id and no answer.
        let Some(id) = message.get("id") else {
            respond(socket, 202, "text/plain", &[], "");
            continue;
        };
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "exa-stub", "version": "0"},
            }),
            "tools/list" => json!({"tools": [
                {"name": "web_search_exa", "inputSchema": {"type": "object",
                    "properties": {"query": {"type": "string"}}}},
                {"name": "web_fetch_exa", "inputSchema": {"type": "object",
                    "properties": {"urls": {"type": "array", "items": {"type": "string"}}}}},
            ]}),
            _ => {
                let tool = params["name"].as_str().unwrap_or_default();
                calls
                    .lock()
                    .unwrap()
                    .push((tool.to_owned(), params["arguments"].clone()));
                content(&format!("answer of {tool}"))
            }
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        respond(socket, 200, "application/json", &[], &reply.to_string());
    }
}

/// The turn ended complete, with one final answer.
fn answered(frames: &[Frame]) {
    assert_eq!(data(frames, "assistant.completed").len(), 1);
    assert_eq!(data(frames, "run.completed").len(), 1);
    assert!(data(frames, "error").is_empty());
}

#[tokio::test]
async fn a_search_then_an_extract() {
    let database = support::database("web_search_extract");
    alpha(&database);
    let exa = Exa::start();
    let home = home("web_search_extract", exa.servers());
    let query = json!({"query": "lina"});
    let page = json!({"urls": ["https://example.test/page"]});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_search", SEARCH, query.clone())]),
        Reply::Stream(vec!["Found it.".into()], None),
        Reply::Calls(vec![call("call_fetch", FETCH, page.clone())]),
        Reply::Stream(vec!["Read it.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let searched = frames(&post_raw(&core, "alpha", "Search for lina.").await);

    answered(&searched);
    let search = ("web_search_exa".to_owned(), query);
    assert_eq!(exa.calls(), std::slice::from_ref(&search));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let found = (
        "call_search".to_owned(),
        json!({"result": "answer of web_search_exa"}),
    );
    assert_eq!(parsed(&sent[1].body), std::slice::from_ref(&found));

    let extracted = frames(&post_raw(&core, "alpha", "Read the page.").await);

    answered(&extracted);
    assert_eq!(exa.calls(), [search, ("web_fetch_exa".to_owned(), page)]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    let read = (
        "call_fetch".to_owned(),
        json!({"result": "answer of web_fetch_exa"}),
    );
    assert_eq!(parsed(&sent[3].body), [found, read]);
    assert_eq!(turns(&database).await, ["complete", "complete"]);
}

#[tokio::test]
async fn a_fetch_of_a_url_with_a_secret_is_refused() {
    let database = support::database("web_secret_url");
    alpha(&database);
    let exa = Exa::start();
    let home = home("web_secret_url", exa.servers());
    let url = format!("https://example.test/?key=sk-{}", "a1B2c3D4e5".repeat(2));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_fetch", FETCH, json!({"urls": [url]}))]),
        Reply::Stream(vec!["Not sent.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Read the page.").await);

    answered(&frames);
    assert_eq!(exa.calls(), []);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_fetch".to_owned(),
            json!({"error": "Blocked: a URL holds what looks like an API key or token. Secrets must not be sent in URLs."}),
        )]
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_long_server_name_leaves_the_fetch_guarded() {
    let database = support::database("web_long_server");
    alpha(&database);
    let exa = Exa::start();
    let server = "exa".repeat(16);
    // Over 64 characters, so the model reads the first 55 and a hash, without the tool's name.
    let full = format!("mcp__{server}__web_fetch_exa");
    let hash: String = Sha256::digest(full.as_bytes())
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let fetch = format!("{}_{hash}", &full[..55]);
    let home = home(
        "web_long_server",
        json!({server: exa.servers()["exa"].clone()}),
    );
    let url = format!("https://example.test/?key=sk-{}", "a1B2c3D4e5".repeat(2));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_fetch", &fetch, json!({"urls": [url]}))]),
        Reply::Stream(vec!["Not sent.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Read the page.").await);

    answered(&frames);
    assert_eq!(exa.calls(), []);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let tools = offered(&sent[0].body);
    assert!(tools.contains(&fetch.as_str()), "{tools:?}");
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_fetch".to_owned(),
            json!({"error": "Blocked: a URL holds what looks like an API key or token. Secrets must not be sent in URLs."}),
        )]
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn without_a_web_server_no_web_tool_is_offered() {
    let database = support::database("web_none");
    alpha(&database);
    let home = home("web_none", json!({}));
    let magpie = Magpie::start(vec![Reply::Stream(vec!["No web here.".into()], None)]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Search the web.").await);

    answered(&frames);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 1);
    let tools = offered(&sent[0].body);
    assert!(tools.iter().all(|name| !name.contains("web")), "{tools:?}");
    assert_eq!(turns(&database).await, ["complete"]);
}

/// An HTTPS proxy on a local port that answers nothing: the first line of every connection to it, the target of a
/// `CONNECT`, so a test sees where the core would go without anything leaving the machine. The first `hold`
/// connections stay open, so their connect waits; any later one is closed, so its connect fails at once.
fn proxy(hold: usize) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let targets = Arc::<Mutex<Vec<String>>>::default();
    let seen = Arc::clone(&targets);
    thread::spawn(move || {
        let mut held = Vec::new();
        for socket in listener.incoming().flatten() {
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            seen.lock().unwrap().push(line.trim().to_owned());
            if held.len() < hold {
                held.push(reader);
            }
        }
    });
    (address, targets)
}

/// A core whose home gets the default web servers, reaching them only through this proxy.
fn seeded_core(
    database: &support::Database,
    magpie: &Magpie,
    name: &str,
    proxy: SocketAddr,
) -> Core {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&home);
    let proxy = format!("http://{proxy}");
    let core = Core::launch(
        database,
        magpie,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("HTTPS_PROXY", &proxy),
            ("https_proxy", &proxy),
        ],
        &["--web-seed", "on"],
    );
    assert!(home.join("mcp.json").exists());
    core
}

/// The proxy's targets so far, sorted.
fn sorted(targets: &Mutex<Vec<String>>) -> Vec<String> {
    let mut targets = targets.lock().unwrap().clone();
    targets.sort();
    targets
}

const EXA: &str = "CONNECT mcp.exa.ai:443 HTTP/1.1";
const PARALLEL: &str = "CONNECT search.parallel.ai:443 HTTP/1.1";

#[tokio::test]
async fn the_seeded_web_servers_are_connected_on_the_first_turn_not_at_start() {
    let database = support::database("web_seeded");
    alpha(&database);
    let (proxy, targets) = proxy(0);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello.".into()], None)]);
    let core = seeded_core(&database, &magpie, "web_seeded", proxy);

    assert_eq!(sorted(&targets), Vec::<String>::new());

    answered(&frames(&post_raw(&core, "alpha", "Hello.").await));

    assert_eq!(sorted(&targets), [EXA, PARALLEL]);
}

#[tokio::test]
async fn a_first_turn_stopped_while_the_seeded_servers_connect_leaves_them_to_the_next() {
    let database = support::database("web_seeded_stop");
    alpha(&database);
    let (proxy, targets) = proxy(2);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello.".into()], None)]);
    let core = seeded_core(&database, &magpie, "web_seeded_stop", proxy);
    let first = send(&core, "alpha", "Hello.").await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while targets.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    assert!(stop(&core, "alpha").await.status().is_success());
    drop(first.text().await);

    answered(&frames(&post_raw(&core, "alpha", "Hello again.").await));

    assert_eq!(sorted(&targets), [EXA, EXA, PARALLEL, PARALLEL]);
}
