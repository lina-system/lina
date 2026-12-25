use std::time::Duration;

use lina_core::nodes::{self, Ask, Asked, FailingTool, Failure, FailureKind, Os};
use lina_core::store::AgentId;
use serde_json::{Value, json};

use crate::{facts, set_agents, store, support};

#[tokio::test]
async fn a_failing_tool_keeps_its_since_leaves_when_no_longer_named_and_opens_no_todo() {
    let db = support::database("machine_failing");
    set_agents(&db, &["alpha"]);
    let s = store(&db, 1).await;
    let m = sh! { &s, |tx| Ok(nodes::machine_invite(tx, "box", &AgentId::new("alpha"), "code", Duration::from_secs(60)).await?.unwrap()) };
    let f = facts(Os::Linux, Vec::new(), 0, 1, 1);
    let poll = async |failing: &[FailingTool]| -> Value {
        sh! { &s, |tx| {
            nodes::machine_seen(tx, m, &[], &f).await?;
            nodes::machine_tools(tx, m, failing).await?;
            Ok(serde_json::to_value(&nodes::machines(tx).await?[0]).unwrap()["tools"].clone())
        } }
    };
    let said = |kind, exit_code, tail: &str| FailingTool {
        tool: "claude".into(),
        failure: Failure {
            kind,
            exit_code,
            tail: tail.into(),
        },
    };
    let claude = |kind, exit_code| said(kind, exit_code, "not signed in");
    let first = poll(&[claude(FailureKind::NoToken, Some(1))]).await;
    eq! { first[0]["state"], "failing" };
    let since = first[0]["failure"]["since"].as_i64().unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = poll(&[claude(FailureKind::Version, None)]).await;
    eq! { second[0]["failure"], json!({"kind": "version", "exitCode": null, "tail": "not signed in", "since": since}) };
    eq! { sh! { &s, |tx| nodes::machine_ask(tx, "box", Ask::SignIn { tool: "claude" }).await }, Asked::Started };
    // A node of an older version sends the last 2000 bytes as they were printed, here of one line and of several.
    let token = format!("ghp_{}", "aB3d".repeat(9));
    let whole = format!("remote: {token}\nnot signed in");
    let cut = format!("{}\n{}", &token[20..], "z".repeat(1979));
    let line = cut.replace('\n', " ");
    // The node of this version has masked and cut before it sends.
    let full = format!("{}\nhint", "y".repeat(Failure::TAIL_MAX - 5));
    for (sent, kept) in [
        (&whole, "not signed in"),
        (&cut, "zzz"),
        (&line, "zzz"),
        (&full, "yyy"),
    ] {
        poll(&[said(FailureKind::NoToken, Some(1), sent)]).await;
        let stored: String = q1! { &s, "SELECT failing::text FROM public.nodes" };
        assert!(
            !stored.contains(&token[token.len() - 8..]) && stored.contains(kept),
            "{stored}"
        );
    }
    let n: i64 = q1! { &s, "SELECT count(*) FROM goals.todos" };
    eq! { (poll(&[]).await, n), (json!([]), 0) };
}

#[test]
fn an_older_runners_report_and_a_word_the_core_does_not_know_read_as_unknown() {
    for sent in [
        json!({"tool": "claude", "why": "it failed", "recommend": "sign in"}),
        json!({"tool": "claude", "kind": "melted"}),
    ] {
        let read: FailingTool = serde_json::from_value(sent).unwrap();
        eq! { (read.failure.clone(), read.failure.kind), (Failure::default(), FailureKind::Unknown) };
    }
}
