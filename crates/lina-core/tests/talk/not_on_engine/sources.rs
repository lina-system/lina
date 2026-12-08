//! What a turn reads outside the conversation is kept whole (lina#1899): three pages fetched through a local MCP
//! endpoint and a file read with read_file, each a row of memory.sources a span can cite, while the model reads what it
//! read before.

use std::collections::BTreeMap;
use std::fs;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};

use crate::mcp::{call, content, core, home, post_raw, read_request, respond};
use crate::{AgentId, Store, alpha, owner, turns, workdir};

const FETCH: &str = "mcp__exa__web_fetch_exa";

fn sha256(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// Exa's MCP endpoint on a local port with its fetch tool, which answers each address with the page it is given for it.
struct Exa {
    address: SocketAddr,
}

impl Exa {
    fn start(pages: BTreeMap<String, String>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let pages = Arc::new(pages);
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let pages = Arc::clone(&pages);
                thread::spawn(move || connection(socket, &pages));
            }
        });
        Self { address }
    }

    fn servers(&self) -> Value {
        json!({"exa": {"url": format!("http://{}/mcp", self.address)}})
    }
}

fn connection(socket: TcpStream, pages: &BTreeMap<String, String>) {
    let mut reader = BufReader::new(socket);
    while let Some((method, _, _, body)) = read_request(&mut reader) {
        let socket = reader.get_mut();
        if method != "POST" {
            respond(socket, 405, "text/plain", &[], "");
            continue;
        }
        let message: Value = serde_json::from_slice(&body).unwrap_or_default();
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
                {"name": "web_fetch_exa", "inputSchema": {"type": "object",
                    "properties": {"urls": {"type": "array", "items": {"type": "string"}}}}},
            ]}),
            _ => {
                let url = params["arguments"]["urls"][0].as_str().unwrap_or_default();
                content(pages.get(url).map_or("no such page", String::as_str))
            }
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        respond(socket, 200, "application/json", &[], &reply.to_string());
    }
}

/// A source as the store has it.
struct Source {
    kind: String,
    origin: String,
    sha256: String,
    bytes: i64,
    body: Option<String>,
    /// The call whose tool row carried it.
    call: String,
    /// How many turns hold its turn id.
    turns: i64,
}

/// The sources of the store, in the order they were kept, read as the owner, whom row-level security does not limit.
async fn sources(database: &Database) -> Vec<Source> {
    owner(database)
        .await
        .query(
            "SELECT s.kind, s.origin, s.sha256, s.bytes, s.body, m.tool_call_id,
                    (SELECT count(*) FROM memory.turns t WHERE t.turn_id = s.turn_id)
            FROM memory.sources s JOIN memory.messages m USING (message_id) ORDER BY s.source_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| Source {
            kind: row.get(0),
            origin: row.get(1),
            sha256: row.get(2),
            bytes: row.get(3),
            body: row.get(4),
            call: row.get(5),
            turns: row.get(6),
        })
        .collect()
}

/// The content of each tool row, `(call id, content)` in order.
async fn rows(database: &Database) -> Vec<(String, String)> {
    owner(database)
        .await
        .query(
            "SELECT tool_call_id, content FROM memory.messages WHERE role = 'tool' ORDER BY message_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

/// lina#258.
#[tokio::test]
async fn three_pages_and_a_file_are_kept_whole_and_a_span_of_one_reads_back() {
    let database = support::database("sources_whole");
    alpha(&database);
    let workdir = workdir(&database, "sources_whole");
    // Longer than the result budget of an MCP tool, so its tool row is shortened, and it starts with a character of
    // two bytes, so a span counts characters and not bytes.
    let long = format!("Café au lait. {}", "word ".repeat(30_000));
    let pages: BTreeMap<String, String> = [
        ("https://example.test/one", "The first page.".to_owned()),
        ("https://example.test/two", long.clone()),
        ("https://example.test/three", "The third page.".to_owned()),
    ]
    .into_iter()
    .map(|(url, text)| (url.to_owned(), text))
    .collect();
    let exa = Exa::start(pages.clone());
    let home = home("sources_whole_home", exa.servers());
    // More than the 2000 lines of a page.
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
            call("call_file", "read_file", json!({"path": "log.txt"})),
        ]),
        Reply::Stream(vec!["Read them all.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    post_raw(&core, "alpha", "Read these.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let kept = sources(&database).await;
    let origin = fs::canonicalize(workdir.join("log.txt")).unwrap();
    let expected = [
        (
            "web_page",
            "https://example.test/one",
            "call_one",
            pages["https://example.test/one"].clone(),
        ),
        (
            "web_page",
            "https://example.test/two",
            "call_two",
            long.clone(),
        ),
        (
            "web_page",
            "https://example.test/three",
            "call_three",
            pages["https://example.test/three"].clone(),
        ),
        ("file", origin.to_str().unwrap(), "call_file", file.clone()),
    ];
    assert_eq!(kept.len(), expected.len());
    for (source, (kind, origin, call, text)) in kept.iter().zip(&expected) {
        assert_eq!(
            (
                source.kind.as_str(),
                source.origin.as_str(),
                source.call.as_str()
            ),
            (*kind, *origin, *call)
        );
        assert_eq!(source.sha256, sha256(text));
        assert_eq!(source.bytes, text.len() as i64);
        assert_eq!(source.body.as_deref(), Some(text.as_str()));
        assert_eq!(source.turns, 1);
    }

    // The model read what it read before: the long page shortened, the file as one page, and no source member.
    let rows = rows(&database).await;
    assert!(rows[1].1.starts_with("<persisted-output>"));
    let page: Value = serde_json::from_str(&rows[3].1).unwrap();
    assert_eq!(page["total_lines"], 2500);
    assert!(
        page["content"]
            .as_str()
            .unwrap()
            .ends_with("2000|line 2000 of the log")
    );
    assert!(
        rows.iter()
            .all(|(_, content)| !content.contains("\"source\""))
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let read: Vec<&str> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(read.len(), 4);
    assert!(read.iter().all(|content| !content.contains("\"source\"")));

    // A span of the long page reads back with both digests checked.
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (state, text, digest) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let id: i64 = transaction
                .query_one(
                    "SELECT source_id FROM memory.sources WHERE origin = $1",
                    &[&"https://example.test/two"],
                )
                .await?
                .get(0);
            let span: i64 = transaction
                .query_one("SELECT memory.add_span($1, 2, 13)", &[&id])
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
            Ok((
                read.get::<_, String>(0),
                read.get::<_, Option<String>>(1),
                digest,
            ))
        })
        .await
        .unwrap();
    let selected: String = long.chars().skip(2).take(11).collect();
    assert_eq!(selected, "fé au lait.");
    assert_eq!(
        (state.as_str(), text.as_deref()),
        ("ok", Some(selected.as_str()))
    );
    assert_eq!(digest, sha256(&selected));
}

/// lina#258.
#[tokio::test]
async fn a_file_above_eight_mebibytes_is_kept_by_its_digest_alone() {
    let database = support::database("sources_large");
    alpha(&database);
    let workdir = workdir(&database, "sources_large");
    let file: String = (0..9 * 1024 * 1024 / 64)
        .map(|n| format!("{n:063}\n"))
        .collect();
    fs::write(workdir.join("big.txt"), &file).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call(
            "call_big",
            "read_file",
            json!({"path": "big.txt"}),
        )]),
        Reply::Stream(vec!["Read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post_raw(&core, "alpha", "Read the big file.").await;

    let kept = sources(&database).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].kind, "file");
    assert_eq!(kept[0].body, None);
    assert_eq!(kept[0].bytes, file.len() as i64);
    assert_eq!(kept[0].sha256, sha256(&file));
}

/// lina#258.
#[tokio::test]
async fn a_failed_call_keeps_nothing_and_a_file_read_twice_is_kept_once() {
    let database = support::database("sources_once");
    alpha(&database);
    let workdir = workdir(&database, "sources_once");
    fs::write(workdir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let read = |id: &str, arguments: Value| call(id, "read_file", arguments);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read("call_missing", json!({"path": "missing.txt"})),
            read("call_first", json!({"path": "a.txt"})),
            read("call_second", json!({"path": "a.txt", "offset": 2})),
        ]),
        Reply::Stream(vec!["Read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post_raw(&core, "alpha", "Read the files.").await;

    let kept = sources(&database).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].call, "call_first");
    assert_eq!(kept[0].body.as_deref(), Some("one\ntwo\nthree\n"));
}
