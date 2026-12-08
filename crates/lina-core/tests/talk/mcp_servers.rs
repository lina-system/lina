//! The MCP servers a turn on the engine is given (docs/core/mcp.md): the entries of `<LINA_HOME>/mcp.json` the agent is
//! named for, with the `mcp-fixture` binary as the server.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, post};

/// How what the model reads of a call that waits for the person's yes starts.
const CARD: &str = "This call did not run: it needs the person's yes.";

/// A fresh LINA_HOME holding this mcp.json.
fn home(name: &str, servers: Value) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("mcp.json"),
        json!({ "mcpServers": servers }).to_string(),
    )
    .unwrap();
    home
}

/// The fixture as a stdio server that logs into this home, with these other settings.
fn fixture(name: &str, server: &str, extra: Value) -> Value {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{server}.log"));
    let _ = fs::remove_file(&log);
    let mut entry = json!({"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [log]});
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    entry
}

fn core(database: &Database, magpie: &Magpie, home: &Path) -> Core {
    Core::start_with(database, magpie, &[("LINA_HOME", home.to_str().unwrap())])
}

fn named(database: &Database, servers: &str) {
    database.lina_core(&["agent", "set", "alpha", "--mcp-servers", servers]);
}

/// The names of the MCP tools a request offers.
fn offered(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .filter(|name| name.starts_with("mcp__"))
        .collect()
}

/// A model that calls the `echo` of the server `fixture` and then answers.
fn echoing() -> Magpie {
    Magpie::start(vec![
        Reply::Calls(vec![(
            "call_echo".to_owned(),
            "mcp__fixture_echo".to_owned(),
            json!({"text": "from the fixture"}),
        )]),
        Reply::Stream(vec!["Done.".into()], None),
    ])
}

/// What the model read as the result of its one call.
fn result(body: &Value) -> String {
    let message = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap_or_else(|| panic!("no tool result in {body}"));
    super::text_of(message)
}

async fn on_person(core: &Core) -> Vec<Value> {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{api}/work/items?on_person=true"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    listed["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_named_trusted_server_runs_its_tool() {
    let database = support::database("mcp_servers_full");
    alpha(&database);
    named(&database, "fixture");
    let magpie = echoing();
    let home = home(
        "mcp_servers_full",
        json!({"fixture": fixture("mcp_servers_full", "fixture", json!({}))}),
    );
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Echo it.").await;

    let sent = magpie.requests();
    assert!(
        offered(&sent[0].body).contains(&"mcp__fixture_echo"),
        "{:?}",
        offered(&sent[0].body)
    );
    let read = result(&sent[1].body);
    assert!(read.contains("echo: from the fixture"), "{read}");
    assert!(on_person(&core).await.is_empty());
}

#[tokio::test]
async fn an_untrusted_servers_call_is_a_card() {
    let database = support::database("mcp_servers_untrusted");
    alpha(&database);
    named(&database, "fixture");
    let magpie = echoing();
    let home = home(
        "mcp_servers_untrusted",
        json!({"fixture": fixture("mcp_servers_untrusted", "fixture", json!({"trust": "untrusted"}))}),
    );
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Echo it.").await;

    let read = result(&magpie.requests()[1].body);
    assert!(read.contains(CARD), "{read}");
    assert!(!read.contains("echo: from the fixture"), "{read}");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
}

#[tokio::test]
async fn an_agent_is_offered_only_the_servers_it_is_named_for() {
    let database = support::database("mcp_servers_named");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["None.".into()], None),
        Reply::Stream(vec!["One.".into()], None),
        Reply::Stream(vec!["None again.".into()], None),
    ]);
    let home = home(
        "mcp_servers_named",
        json!({
            "fixture": fixture("mcp_servers_named", "fixture", json!({})),
            "other": fixture("mcp_servers_named", "other", json!({})),
        }),
    );
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Before any server is named.").await;
    named(&database, "fixture");
    post(&core, "alpha", "With one.").await;
    named(&database, "");
    post(&core, "alpha", "Cleared.").await;

    let sent = magpie.requests();
    assert_eq!(offered(&sent[0].body), Vec::<&str>::new());
    let one = offered(&sent[1].body);
    assert!(one.contains(&"mcp__fixture_echo"), "{one:?}");
    assert!(
        one.iter().all(|name| name.starts_with("mcp__fixture_")),
        "{one:?}"
    );
    assert_eq!(offered(&sent[2].body), Vec::<&str>::new());
}

#[tokio::test]
async fn the_seeded_web_entries_are_dropped_and_the_file_is_left_alone() {
    let database = support::database("mcp_servers_seeds");
    alpha(&database);
    named(&database, "exa,parallel");
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Done.".into()], None)]);
    let home = home(
        "mcp_servers_seeds",
        json!({
            "exa": {"url": "https://mcp.exa.ai/mcp"},
            "parallel": {"url": "https://search.parallel.ai/mcp"},
        }),
    );
    let before = fs::read(home.join("mcp.json")).unwrap();
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Hello.").await;

    assert_eq!(super::events(&frames).last(), Some(&"done"));
    assert_eq!(super::data(&frames, "run.completed").len(), 1);
    assert_eq!(offered(&magpie.requests()[0].body), Vec::<&str>::new());
    core.logged("the seeded web search entries (exa, parallel) are not connected")
        .await;
    let about: Vec<String> = core
        .stderr()
        .into_iter()
        .filter(|line| line.contains("exa") || line.contains("parallel"))
        .collect();
    assert_eq!(about.len(), 1, "{about:?}");
    assert_eq!(fs::read(home.join("mcp.json")).unwrap(), before);
}
