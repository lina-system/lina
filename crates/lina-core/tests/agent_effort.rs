//! An agent's reasoning effort against the levels the gateway lists for its model (lina#1721): `agent set` refuses an
//! effort the model does not take and names the levels it takes, takes any effort when the gateway lists no levels
//! or cannot be read, and `agent list` marks a stored effort the model does not take.

#[expect(
    dead_code,
    reason = "these tests run lina-core with a gateway of their own"
)]
mod support;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::thread;

use serde_json::json;
use support::Database;

/// A gateway whose `GET /models` lists `picky` with three levels and `plain` with none; its base URL.
fn gateway() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let body = json!({"object": "list", "data": [
        {"id": "picky", "reasoning_levels": ["low", "high", "xhigh"]},
        {"id": "plain", "reasoning_levels": []},
    ]})
    .to_string();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    base
}

fn lina_core(database: &Database, base: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(args)
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .env("MAGPIE_API_KEY", "a-key")
        .env("MAGPIE_BASE_URL", base)
        .output()
        .unwrap()
}

fn succeeds(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn refused(output: &Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn agent_set_refuses_an_effort_the_model_does_not_take_and_names_the_levels() {
    let database = support::database("agent_effort_refused");
    let base = gateway();
    let model_alone = lina_core(&database, &base, &["agent", "set", "a", "--model", "picky"]);
    assert_eq!(
        refused(&model_alone),
        "lina-core: the model picky does not take the reasoning effort medium; it takes low, high, xhigh\n"
    );
    succeeds(&lina_core(
        &database,
        &base,
        &[
            "agent",
            "set",
            "a",
            "--model",
            "picky",
            "--reasoning-effort",
            "high",
        ],
    ));
    let effort_alone = lina_core(
        &database,
        &base,
        &["agent", "set", "a", "--reasoning-effort", "max"],
    );
    assert!(refused(&effort_alone).contains("it takes low, high, xhigh"));
    let list = succeeds(&lina_core(&database, &base, &["agent", "list"]));
    assert_eq!(list, "a\tpicky\thigh\n");
}

#[test]
fn agent_set_takes_any_effort_when_the_gateway_names_no_levels_or_cannot_be_read() {
    let database = support::database("agent_effort_taken");
    let base = gateway();
    succeeds(&lina_core(
        &database,
        &base,
        &[
            "agent",
            "set",
            "a",
            "--model",
            "plain",
            "--reasoning-effort",
            "max",
        ],
    ));
    succeeds(&lina_core(
        &database,
        &base,
        &["agent", "set", "b", "--model", "unlisted"],
    ));
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/v1", listener.local_addr().unwrap())
    };
    succeeds(&lina_core(
        &database,
        &closed,
        &["agent", "set", "c", "--model", "picky"],
    ));
    let list = succeeds(&lina_core(&database, &base, &["agent", "list"]));
    assert_eq!(
        list,
        "a\tplain\tmax\nb\tunlisted\tmedium\n\
         c\tpicky\tmedium\tnot taken by its model, which takes low, high, xhigh\n"
    );
}
