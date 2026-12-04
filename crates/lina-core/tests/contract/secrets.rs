use std::fs;
use std::path::Path;
use std::time::Instant;

use serde_json::{Value, json};

use super::server::{Core, GOAL_DRIVER_ON};
use super::{Duration, Magpie, Reply, agents, get, goal, item, store, support};

/// The result of the call `id` as the model read it, once a request carried it.
pub(super) fn result(magpie: &Magpie, id: &str) -> Option<Value> {
    let requests = magpie.requests();
    let messages = requests.iter().flat_map(|request| {
        request.body["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    });
    let content = messages
        .into_iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)?;
    Some(serde_json::from_str(content["content"].as_str().unwrap()).unwrap())
}

#[tokio::test]
async fn a_write_in_a_goal_session_is_a_tier_2_decision_of_the_agent_that_holds_its_data() {
    let database = support::database("contract_secrets_decision");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Sign up for the newsletter").await;
    let call = |id: &str, name: &str, arguments: Value| {
        Reply::Calls(vec![(id.into(), name.into(), arguments)])
    };
    let magpie = Magpie::start(vec![
        call(
            "call_add",
            "secrets",
            json!({"action": "add", "title": "newsletter", "fields": [{"label": "password", "source": "generate"}]}),
        ),
        call(
            "call_stop",
            "goal_set",
            json!({"state": "stopped", "why": "enough"}),
        ),
        Reply::Stream(vec!["Stopped.".into()], None),
    ]);
    // An empty stand-in vault, read from this test's file.
    let vault = Path::new(env!("CARGO_TARGET_TMPDIR")).join("contract_secrets_decision-vault.json");
    fs::write(&vault, "{}").unwrap();
    let args = [GOAL_DRIVER_ON, &["--secrets", "test-vault"]].concat();
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_CORE_STAND_IN", vault.to_str().unwrap())],
        &args,
    );

    // The tool writes the decision in its own transaction, before the round stores its result and sends it on, so
    // the wait is for both.
    let deadline = Instant::now() + Duration::from_secs(40);
    let (read, added) = loop {
        let read = item(&core, goal.0).await;
        let decided = read["goal"]["decisions"]
            .as_array()
            .is_some_and(|decisions| !decisions.is_empty());
        if let (true, Some(added)) = (decided, result(&magpie, "call_add")) {
            break (read, added);
        }
        assert!(
            Instant::now() < deadline,
            "the session wrote no decision or sent no result for call_add"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let data = json!({"action": "add", "title": "newsletter", "fields": ["password"], "vault": "test-vault"});
    assert_eq!(added, data);
    assert_eq!(
        read["goal"]["decisions"],
        json!([{"sentence": null, "data": data, "origin": "agent", "tier": 2}])
    );
    assert_eq!(read["goal"]["decided"], json!([]));
    // The same write is the agent's notice, about the goal; its sentence is the agent's to write, never the core's.
    let notices = get(&core, "work", "GET /notices", "/notices").await.json();
    let notice = &notices["notices"][0];
    assert_eq!(
        (
            &notice["kind"],
            &notice["agent"],
            &notice["data"],
            &notice["item_id"]
        ),
        (
            &json!("secret_write"),
            &json!("alpha"),
            &data,
            &json!(goal.0)
        )
    );
}
