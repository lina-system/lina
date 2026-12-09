//! What an MCP server's tool answered on a turn on the engine is kept as the turn's sources (lina#356): a page for a
//! fetch tool, the tool's result under its name for any other, each linked to the call's tool row.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::magpie::{Magpie, Reply};
use crate::support::{self, Database};

use super::{AgentId, Store, alpha, core_at, owner, post, results, scratch, turns, workdir};

/// The fetch tool of the server `pages`, as the engine names it for the model.
const FETCH: &str = "mcp__pages_web_fetch_exa";

fn sha256(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text))
}

fn call(id: &str, tool: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), tool.to_owned(), arguments)
}

/// A fresh LINA_HOME holding these servers in its mcp.json.
fn home(name: &str, servers: Value) -> PathBuf {
    let home = scratch(&format!("{name}-home"));
    fs::write(
        home.join("mcp.json"),
        json!({ "mcpServers": servers }).to_string(),
    )
    .unwrap();
    home
}

fn named(database: &Database, servers: &str) {
    database.lina_core(&["agent", "set", "alpha", "--mcp-servers", servers]);
}

/// The address the stub answers with a list as its structured content, and no text.
const LISTED: &str = "https://example.test/listed";

/// The address the stub answers with a link to what it made, and no text.
const LINKED: &str = "https://example.test/linked";

/// An MCP endpoint on a local port with Exa's fetch tool, which answers each address with the page it is given for it.
fn pages(pages: BTreeMap<String, String>) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let pages = Arc::new(pages);
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let pages = Arc::clone(&pages);
            thread::spawn(move || connection(socket, &pages));
        }
    });
    address
}

fn connection(socket: TcpStream, pages: &BTreeMap<String, String>) {
    let mut reader = BufReader::new(socket);
    while let Some((method, body)) = request(&mut reader) {
        let socket = reader.get_mut();
        if method != "POST" {
            respond(socket, 405, "");
            continue;
        }
        let message: Value = serde_json::from_slice(&body).unwrap_or_default();
        let Some(id) = message.get("id") else {
            respond(socket, 202, "");
            continue;
        };
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "pages-stub", "version": "0"},
            }),
            "tools/list" => json!({"tools": [
                {"name": "web_fetch_exa", "inputSchema": {"type": "object",
                    "properties": {"urls": {"type": "array", "items": {"type": "string"}}}}},
            ]}),
            "tools/call" => {
                let url = params["arguments"]["urls"][0].as_str().unwrap_or_default();
                if url == LISTED {
                    json!({"content": [], "structuredContent": [7, 9]})
                } else if url == LINKED {
                    json!({"content": [{"type": "resource_link", "uri": "https://example.test/report.csv",
                        "name": "report.csv", "mimeType": "text/csv"}]})
                } else {
                    let text = pages.get(url).map_or("no such page", String::as_str);
                    json!({"content": [{"type": "text", "text": text}]})
                }
            }
            _ => json!({}),
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        respond(socket, 200, &reply.to_string());
    }
}

/// The method and body of the next request, or none at the end of the connection.
fn request(reader: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let method = line.split_whitespace().next()?.to_owned();
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((method, body))
}

fn respond(socket: &mut TcpStream, status: u16, body: &str) {
    let _ = write!(
        socket,
        "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

/// A source as the store has it: `(kind, origin, call, body)`, each checked to hold its body's digest and size.
async fn sources(database: &Database) -> Vec<(String, String, String, String)> {
    let mut kept: Vec<(String, String, String, String)> = owner(database)
        .await
        .query(
            "SELECT s.kind, s.origin, m.tool_call_id, s.body, s.sha256, s.bytes
            FROM memory.sources s JOIN memory.messages m USING (message_id) WHERE s.turn_id = m.turn_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let body: String = row.get(3);
            assert_eq!(
                (row.get::<_, String>(4), row.get::<_, i64>(5)),
                (sha256(&body), body.len() as i64)
            );
            (row.get(0), row.get(1), row.get(2), body)
        })
        .collect();
    kept.sort_by(|a, b| a.2.cmp(&b.2));
    kept
}

/// The text of the span of characters `start..end` of the source from `origin`, as `memory.read_span` gives it, and
/// the span's digest.
async fn span(
    database: &Database,
    origin: &str,
    start: i32,
    end: i32,
) -> (String, Option<String>, String) {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let id: i64 = transaction
                .query_one(
                    "SELECT source_id FROM memory.sources WHERE origin = $1",
                    &[&origin],
                )
                .await?
                .get(0);
            let span: i64 = transaction
                .query_one("SELECT memory.add_span($1, $2, $3)", &[&id, &start, &end])
                .await?
                .get(0);
            let read = transaction
                .query_one("SELECT state, text FROM memory.read_span($1)", &[&span])
                .await?;
            let digest: String = transaction
                .query_one(
                    "SELECT sha256 FROM memory.spans WHERE span_id = $1",
                    &[&span],
                )
                .await?
                .get(0);
            Ok((read.get(0), read.get(1), digest))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn three_pages_and_a_file_are_kept_whole_and_a_span_of_one_reads_back() {
    let database = support::database("engine_mcp_sources_whole");
    alpha(&database);
    named(&database, "pages");
    let workdir = workdir(&database, "engine_mcp_sources_whole");
    // Longer than the model is shown of a result, and it starts with a character of two bytes, so a span counts
    // characters and not bytes.
    let long = format!("Café au lait. {}", "word ".repeat(30_000));
    let pages: BTreeMap<String, String> = [
        ("https://example.test/one", "The first page.".to_owned()),
        ("https://example.test/two", long.clone()),
        ("https://example.test/three", "The third page.".to_owned()),
    ]
    .into_iter()
    .map(|(url, text)| (url.to_owned(), text))
    .collect();
    let address = self::pages(pages.clone());
    let home = home(
        "engine_mcp_sources_whole",
        json!({"pages": {"url": format!("http://{address}/mcp")}}),
    );
    // More than the lines of one page of the read tool.
    let file: String = (1..=2500)
        .map(|n| format!("line {n} of the log\n"))
        .collect();
    fs::write(workdir.join("log.txt"), &file).unwrap();
    let fetch = |id: &str, url: &str| call(id, FETCH, json!({"urls": [url]}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            fetch("call_one", "https://example.test/one"),
            fetch("call_two", "https://example.test/two"),
            fetch("call_three", "https://example.test/three"),
            call("call_zfile", "read", json!({"path": "log.txt"})),
        ]),
        Reply::Stream(vec!["Read them all.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    post(&core, "alpha", "Read these.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let page = |call: &str, url: &str| {
        (
            "web_page".to_owned(),
            url.to_owned(),
            call.to_owned(),
            pages[url].clone(),
        )
    };
    let origin = workdir.join("log.txt").to_str().unwrap().to_owned();
    assert_eq!(
        sources(&database).await,
        [
            page("call_one", "https://example.test/one"),
            page("call_three", "https://example.test/three"),
            page("call_two", "https://example.test/two"),
            ("file".to_owned(), origin, "call_zfile".to_owned(), file),
        ]
    );

    // Keeping a source changes nothing the model reads: the long page is shortened as any long result, and no result,
    // stored or sent, has a source member.
    let stored: Vec<String> = owner(&database)
        .await
        .query(
            "SELECT content FROM memory.messages WHERE role = 'tool'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(stored.len(), 4);
    assert!(stored.iter().all(|content| !content.contains("\"source\"")));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let read = results(&sent[1].body);
    assert_eq!(read.len(), 4);
    assert!(
        read.iter()
            .all(|(_, content)| !content.contains("\"source\""))
    );
    let (_, two) = read.iter().find(|(call, _)| call == "call_two").unwrap();
    assert!(two.len() < long.len(), "{}", two.len());

    // A span of the long page reads back with both digests checked.
    let selected: String = long.chars().skip(2).take(11).collect();
    assert_eq!(selected, "fé au lait.");
    assert_eq!(
        span(&database, "https://example.test/two", 2, 13).await,
        ("ok".to_owned(), Some(selected.clone()), sha256(&selected))
    );
}

/// The `mcp-fixture` binary as a stdio server, with these other settings.
fn fixture(name: &str, extra: Value) -> Value {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"));
    let mut entry = json!({"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [log]});
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    entry
}

#[tokio::test]
async fn another_tools_answer_is_kept_under_its_name_with_the_servers_secrets_masked() {
    let database = support::database("engine_mcp_sources_result");
    alpha(&database);
    named(&database, "fixture");
    let home = home(
        "engine_mcp_sources_result",
        json!({"fixture": fixture("engine_mcp_sources_result", json!({
            "env": {"FIXTURE_KEY": "plum-orchard-42"},
        }))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call(
                "call_echo",
                "mcp__fixture_echo",
                json!({"text": "the plan"}),
            ),
            call(
                "call_env",
                "mcp__fixture_env",
                json!({"name": "FIXTURE_KEY"}),
            ),
            // An empty answer keeps nothing.
            call("call_none", "mcp__fixture_env", json!({"name": "NO_SUCH"})),
        ]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    post(&core, "alpha", "Look.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let result = |call: &str, tool: &str, body: &str| {
        (
            "tool_result".to_owned(),
            tool.to_owned(),
            call.to_owned(),
            body.to_owned(),
        )
    };
    assert_eq!(
        sources(&database).await,
        [
            result("call_echo", "mcp__fixture_echo", "echo: the plan"),
            result("call_env", "mcp__fixture_env", "«redacted-secret»"),
        ]
    );
}

#[tokio::test]
async fn a_fetched_address_is_masked_and_a_link_or_a_list_is_kept_as_the_model_reads_it() {
    let database = support::database("engine_mcp_sources_masked");
    alpha(&database);
    named(&database, "pages");
    let secret_page = "https://example.test/dune-lantern-77/page";
    let address = self::pages(BTreeMap::from([(
        secret_page.to_owned(),
        "A page.".to_owned(),
    )]));
    let home = home(
        "engine_mcp_sources_masked",
        json!({"pages": {"url": format!("http://{address}/mcp"), "headers": {"X-Key": "dune-lantern-77"}}}),
    );
    let fetch = |id: &str, url: &str| call(id, FETCH, json!({"urls": [url]}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            fetch("call_link", LINKED),
            fetch("call_list", LISTED),
            fetch("call_secret", secret_page),
        ]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    post(&core, "alpha", "Fetch them.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let kept = sources(&database).await;
    assert_eq!(
        kept,
        [
            (
                "web_page".to_owned(),
                LINKED.to_owned(),
                "call_link".to_owned(),
                "[Resource: https://example.test/report.csv (text/csv)]\nreport.csv".to_owned(),
            ),
            (
                "web_page".to_owned(),
                LISTED.to_owned(),
                "call_list".to_owned(),
                "[\n  7,\n  9\n]".to_owned(),
            ),
            (
                "web_page".to_owned(),
                "https://example.test/«redacted-secret»/page".to_owned(),
                "call_secret".to_owned(),
                "A page.".to_owned(),
            ),
        ]
    );
}
