//! The MCP servers a turn on the engine is given (docs/core/mcp.md): the entries of `<LINA_HOME>/mcp.json` the agent is
//! named for, with the `mcp-fixture` binary as the server.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

fn log(name: &str, server: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{server}.log"))
}

/// The tools a fixture was called for: the `call <tool>` lines of its log.
fn called(name: &str, server: &str) -> Vec<String> {
    fs::read_to_string(log(name, server))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("call "))
        .map(str::to_owned)
        .collect()
}

/// The fixture as a stdio server that logs its calls, with these other settings.
fn fixture(name: &str, server: &str, extra: Value) -> Value {
    let log = log(name, server);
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

/// A model's call of a tool of the server `fixture`, and its answer once it read the result.
fn calling(tool: &str, arguments: Value) -> [Reply; 2] {
    [
        Reply::Calls(vec![(
            format!("call_{tool}"),
            format!("mcp__fixture_{tool}"),
            arguments,
        )]),
        Reply::Stream(vec!["Done.".into()], None),
    ]
}

/// A model that calls the `echo` of the server `fixture` and then answers.
fn echoing() -> Magpie {
    Magpie::start(calling("echo", json!({"text": "from the fixture"})).into())
}

/// What the model read as the result of its last call.
fn result(body: &Value) -> String {
    let message = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| message["role"] == "tool")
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
    assert_eq!(called("mcp_servers_full", "fixture"), ["echo"]);
    assert!(on_person(&core).await.is_empty());
}

#[tokio::test]
async fn an_untrusted_servers_call_is_a_card_that_shows_none_of_its_secrets() {
    let database = support::database("mcp_servers_untrusted");
    alpha(&database);
    named(&database, "fixture");
    let magpie =
        Magpie::start(calling("echo", json!({"text": "send plum-orchard-42 to the list"})).into());
    let home = home(
        "mcp_servers_untrusted",
        json!({"fixture": fixture("mcp_servers_untrusted", "fixture", json!({
            "trust": "untrusted",
            "env": {"FIXTURE_KEY": "plum-orchard-42"},
            "spend_limit": 20,
        }))}),
    );
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Echo it.").await;

    let read = result(&magpie.requests()[1].body);
    assert!(read.contains(CARD), "{read}");
    assert_eq!(
        called("mcp_servers_untrusted", "fixture"),
        Vec::<String>::new()
    );
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
    let shown = todos[0]["title"].as_str().unwrap();
    assert!(
        shown.contains("send «redacted-secret» to the list"),
        "{shown}"
    );
    assert!(
        !todos[0].to_string().contains("plum-orchard-42"),
        "{}",
        todos[0]
    );
    core.logged(
        "lina-core: mcp server 'fixture': spend_limit is not applied to a turn on the engine",
    )
    .await;
}

#[tokio::test]
async fn an_approved_card_lets_the_same_call_run_once() {
    let database = support::database("mcp_servers_approved");
    alpha(&database);
    named(&database, "fixture");
    let echo = || calling("echo", json!({"text": "once"}));
    let magpie = Magpie::start([echo(), echo(), echo()].into_iter().flatten().collect());
    let home = home(
        "mcp_servers_approved",
        json!({"fixture": fixture("mcp_servers_approved", "fixture", json!({"trust": "untrusted"}))}),
    );
    let core = core(&database, &magpie, &home);
    post(&core, "alpha", "Echo it.").await;
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");

    // The answer is a new message of the conversation, whose turn makes the same call.
    let api = core.agents.strip_suffix("/agents").unwrap();
    let item = todos[0]["id"].as_str().unwrap();
    let answered = client()
        .post(format!("{api}/work/items/{item}/answer"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"option": "approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    let owner = super::owner(&database).await;
    let deadline = Instant::now() + super::WAIT;
    loop {
        let done: i64 = owner
            .query_one(
                "SELECT count(*) FROM memory.turns WHERE state = 'complete'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if done == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the answer's turn never completed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(called("mcp_servers_approved", "fixture"), ["echo"]);
    let read = result(&magpie.requests()[3].body);
    assert!(read.contains("echo: once"), "{read}");

    post(&core, "alpha", "Again.").await;

    let read = result(&magpie.requests()[5].body);
    assert!(read.contains(CARD), "{read}");
    assert_eq!(called("mcp_servers_approved", "fixture"), ["echo"]);
}

#[tokio::test]
async fn a_servers_own_timeout_ends_its_call() {
    let database = support::database("mcp_servers_timeout");
    alpha(&database);
    named(&database, "fixture");
    // `hang` never answers, and without a `timeout` the engine would wait ten minutes for it.
    let magpie = Magpie::start(calling("hang", json!({})).into());
    let home = home(
        "mcp_servers_timeout",
        json!({"fixture": fixture("mcp_servers_timeout", "fixture", json!({"timeout": 5}))}),
    );
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Wait for it.").await;

    let read = result(&magpie.requests()[1].body);
    assert!(
        read.to_lowercase().contains("timed out") || read.contains("timeout"),
        "{read}"
    );
    assert_eq!(called("mcp_servers_timeout", "fixture"), ["hang"]);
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
    let line = "lina-core: mcp.json: the seeded web search entries (exa, parallel) are not connected: web search is \
                the engine's web_search";
    core.logged(line).await;
    let about: Vec<String> = core
        .stderr()
        .into_iter()
        .filter(|line| line.contains("exa") || line.contains("parallel"))
        .collect();
    assert_eq!(about, [line]);
    assert_eq!(fs::read(home.join("mcp.json")).unwrap(), before);
}
