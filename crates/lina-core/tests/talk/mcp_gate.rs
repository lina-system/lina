//! The trust gate and the spend limit of the MCP client (lina#1252): a write-capable tool of an untrusted server, and a
//! call that takes a conversation past a server's spend limit, wait for the person's approval before the server hears
//! of them.

use std::time::Instant;

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::mcp::{call, called, core, home, log, parsed, stdio};
use super::{Frame, WAIT, alpha, client, data, events, frames, more, read, send, stop, turns};

/// Reads the stream until a whole approval.request frame arrived, and returns the frames so far.
async fn asked(stream: &mut reqwest::Response, body: &mut String) -> Vec<Frame> {
    let deadline = Instant::now() + WAIT;
    loop {
        let whole = body
            .find("event: approval.request\n")
            .and_then(|start| body[start..].find("\n\n").map(|end| start + end + 2));
        if let Some(end) = whole {
            return frames(&body[..end]);
        }
        assert!(
            more(stream, body, deadline, "a whole approval.request").await,
            "the stream ended with no approval.request: {body}"
        );
    }
}

/// Decides an approval as the stream showed it; the status of the answer.
async fn decide(core: &Core, request: &Value, decision: &str) -> u16 {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let id = request["request_id"].as_str().unwrap();
    client()
        .post(format!("{api}/approvals/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"decision": decision, "content_version": request["content_version"]}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// What the approval of an untrusted `echo` call with the text `one` says.
const ECHO_ONE: &str = "MCP tool 'echo' on untrusted server 'files' wants to run. It is write-capable (no \
                        readOnlyHint=true annotation) and may change something outside LINA.\n\nArguments:\n{\n  \
                        \"text\": \"one\"\n}";

#[tokio::test]
async fn an_untrusted_write_waits_for_approval_and_a_read_only_tool_does_not_ask() {
    let database = support::database("mcp_gate_approve");
    alpha(&database);
    let files = log("mcp_gate_approve");
    let home = home(
        "mcp_gate_approve",
        json!({"files": stdio(&files, json!({"trust": "untrusted"}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_echo", "mcp__files__echo", json!({"text": "one"})),
            call("call_look", "mcp__files__look", json!({"text": "two"})),
        ]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Write one, look at two.").await;
    let mut body = String::new();

    let asked = asked(&mut stream, &mut body).await;

    assert_eq!(
        events(&asked),
        ["talk.started", "run.started", "approval.request"]
    );
    let request = &asked[2].data;
    assert_eq!(request["target"], "MCP server 'files'");
    assert_eq!(request["action_summary"], ECHO_ONE);
    assert!(called(&files).is_empty());

    assert_eq!(decide(&core, request, "approve").await, 200);

    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    assert_eq!(data(&frames, "approval.request").len(), 1);
    let mut ran = called(&files);
    ran.sort();
    assert_eq!(ran, ["echo", "look"]);
    let sent = magpie.requests();
    assert_eq!(
        parsed(&sent[1].body),
        [
            ("call_echo".to_owned(), json!({"result": "echo: one"})),
            ("call_look".to_owned(), json!({"result": "look: two"})),
        ]
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_rejected_untrusted_write_never_reaches_the_server() {
    let database = support::database("mcp_gate_reject");
    alpha(&database);
    let files = log("mcp_gate_reject");
    let home = home(
        "mcp_gate_reject",
        json!({"files": stdio(&files, json!({"trust": "untrusted"}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call(
            "call_echo",
            "mcp__files__echo",
            json!({"text": "one"}),
        )]),
        Reply::Stream(vec!["I left it.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Write one.").await;
    let mut body = String::new();
    let asked = asked(&mut stream, &mut body).await;

    assert_eq!(decide(&core, &asked[2].data, "reject").await, 200);

    read(&mut stream, &mut body, None).await;
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert!(called(&files).is_empty());
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = parsed(&sent[1].body);
    assert_eq!(results[0].0, "call_echo");
    let refusal = results[0].1["error"].as_str().unwrap();
    assert!(refusal.contains("rejected this call"), "{refusal}");
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_stop_while_the_approval_waits_leaves_the_server_uncalled() {
    let database = support::database("mcp_gate_stop");
    alpha(&database);
    let files = log("mcp_gate_stop");
    let home = home(
        "mcp_gate_stop",
        json!({"files": stdio(&files, json!({"trust": "untrusted"}))}),
    );
    let magpie = Magpie::start(vec![Reply::Calls(vec![call(
        "call_echo",
        "mcp__files__echo",
        json!({"text": "one"}),
    )])]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Write one.").await;
    let mut body = String::new();
    asked(&mut stream, &mut body).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
    assert!(called(&files).is_empty());
    assert_eq!(turns(&database).await, ["interrupted"]);
}

#[tokio::test]
async fn a_call_past_the_spend_limit_asks_even_on_a_trusted_server() {
    let database = support::database("mcp_gate_spend");
    alpha(&database);
    let files = log("mcp_gate_spend");
    let costs = json!({
        "trust": "full",
        "tool_costs": {"echo": {"credits": [10, 40], "note": "per page"}},
        "spend_limit": 100,
        "cost_unit": "pages",
    });
    let home = home("mcp_gate_spend", json!({"files": stdio(&files, costs)}));
    let echo = |id: &str, text: &str| {
        Reply::Calls(vec![call(id, "mcp__files__echo", json!({"text": text}))])
    };
    let magpie = Magpie::start(vec![
        echo("call_1", "one"),
        echo("call_2", "two"),
        echo("call_3", "three"),
        Reply::Stream(vec!["Three pages.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Echo three times.").await;
    let mut body = String::new();

    let asked = asked(&mut stream, &mut body).await;

    assert_eq!(data(&asked, "approval.request").len(), 1);
    let request = data(&asked, "approval.request")[0];
    assert_eq!(request["target"], "MCP server 'files'");
    assert_eq!(
        request["action_summary"],
        "MCP tool 'echo' on server 'files' would take this conversation past its spend limit. Costs 10-40 pages \
         (per page). This conversation has used about 80 pages on 'files' (limit 100 pages)."
    );
    assert_eq!(called(&files), ["echo", "echo"]);

    assert_eq!(decide(&core, request, "approve").await, 200);

    read(&mut stream, &mut body, None).await;
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert_eq!(called(&files), ["echo", "echo", "echo"]);
    assert_eq!(turns(&database).await, ["complete"]);
}
