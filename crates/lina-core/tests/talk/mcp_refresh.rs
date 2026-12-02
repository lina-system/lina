//! A server's changed tool list in the MCP client (lina#1252): a conversation keeps the tools it was first offered, and
//! only a new conversation is offered the server's new list.

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::support;
use crate::support::Database;

use super::mcp::{call, core, home, log, offered, post_raw, stdio};
use super::{alpha, data, frames, turns};

/// A second agent, made as `alpha` is.
fn beta(database: &Database) {
    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--display-name",
        "Beta",
        "--specialty",
        "Reviews the code.",
    ]);
}

#[tokio::test]
async fn a_conversation_keeps_its_tools_and_a_new_one_gets_the_changed_list() {
    let database = support::database("mcp_refresh");
    alpha(&database);
    beta(&database);
    let home = home(
        "mcp_refresh",
        json!({"files": stdio(&log("mcp_refresh"), json!({}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_shift", "mcp__files__shift", json!({}))]),
        Reply::Stream(vec!["Shifted.".into()], None),
        Reply::Stream(vec!["Still the same tools.".into()], None),
        Reply::Stream(vec!["New tools.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    for message in ["Shift the tools.", "Again."] {
        let frames = frames(&post_raw(&core, "alpha", message).await);
        assert_eq!(data(&frames, "run.completed").len(), 1);
    }
    let frames = frames(&post_raw(&core, "beta", "Hello.").await);
    assert_eq!(data(&frames, "run.completed").len(), 1);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    for (request, sent) in sent.iter().enumerate() {
        let tools = offered(&sent.body);
        let (kept, gone) = if request < 3 {
            ("mcp__files__shift", "mcp__files__fresh")
        } else {
            ("mcp__files__fresh", "mcp__files__shift")
        };
        assert!(
            tools.contains(&kept) && !tools.contains(&gone),
            "request {request} offers {tools:?}"
        );
    }
    assert_eq!(turns(&database).await, ["complete", "complete"]);
}
