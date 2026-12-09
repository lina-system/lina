//! What the engine's `web_search` found on a turn on the engine is kept as the turn's source (lina#359): a
//! `tool_result` under the tool's name, the text the model read, linked to the call's tool row.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::server::{self, Core};
use crate::support;

use super::{alpha, owner, post, results, scratch, turns};

/// A SearXNG instance on a local port, which answers every search with one result. It is also the proxy of every
/// other request the engine sends, and refuses each one, counted, so no search leaves the machine.
fn searxng(refused: Arc<AtomicUsize>) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let refused = Arc::clone(&refused);
            thread::spawn(move || answer(socket, &refused));
        }
    });
    address
}

fn answer(socket: TcpStream, refused: &AtomicUsize) {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let target = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
    }
    let socket = reader.get_mut();
    // A proxied request names its host; one to this instance names only a path.
    if !target.starts_with('/') {
        refused.fetch_add(1, Ordering::SeqCst);
        let _ = write!(
            socket,
            "HTTP/1.1 403 Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }
    let body = json!({"results": [{
        "url": "https://example.test/plums",
        "title": "When plums ripen",
        "content": "Plums ripen in late summer.",
    }]})
    .to_string();
    let _ = write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// The engine started with the search instance at `address` set and every other request sent to it as the proxy.
fn engine(name: &str, address: SocketAddr) -> String {
    let script = scratch(name).join("engine");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexport SEARXNG_ENDPOINT=http://{address} HTTP_PROXY=http://{address} \
             HTTPS_PROXY=http://{address} NO_PROXY=127.0.0.1,localhost\nexec '{}' \"$@\"\n",
            server::engine().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_web_search_is_kept_as_the_text_the_model_read_under_the_tools_name() {
    let database = support::database("engine_web_search");
    alpha(&database);
    let refused = Arc::new(AtomicUsize::new(0));
    let address = searxng(Arc::clone(&refused));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_search".to_owned(),
            "web_search".to_owned(),
            json!({"query": "when do plums ripen"}),
        )]),
        Reply::Stream(vec!["In late summer.".into()], None),
    ]);
    let engine = engine("engine_web_search", address);
    let core = Core::start_with_args(&database, &magpie, &["--engine", &engine]);

    post(&core, "alpha", "When do plums ripen?").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let sent = magpie.requests();
    let read = results(&sent[1].body);
    let [(call, text)] = read.as_slice() else {
        panic!("{read:?}");
    };
    assert!(text.contains("https://example.test/plums"), "{text}");
    let kept: Vec<(String, String, String, String)> = owner(&database)
        .await
        .query(
            "SELECT s.kind, s.origin, m.tool_call_id, s.body
            FROM memory.sources s JOIN memory.messages m USING (message_id) WHERE s.turn_id = m.turn_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        kept,
        [(
            "tool_result".to_owned(),
            "web_search".to_owned(),
            call.clone(),
            text.clone()
        )]
    );
    // The services before SearXNG in the engine's order were tried and refused here, not reached.
    assert!(refused.load(Ordering::SeqCst) > 0);
}
