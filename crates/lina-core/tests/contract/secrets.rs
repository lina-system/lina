use std::time::Instant;

use serde_json::{Value, json};

use super::server::{Core, GOAL_DRIVER_ON};
use super::{Duration, Magpie, Reply, agents, goal, item, store, support};

/// The result of the call `id` as the model read it.
fn result(magpie: &Magpie, id: &str) -> Value {
    let requests = magpie.requests();
    let messages = requests.iter().flat_map(|request| {
        request.body["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    });
    let content = messages
        .into_iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(content["content"].as_str().unwrap()).unwrap()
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
    let args = [GOAL_DRIVER_ON, &["--secrets", "test-vault"]].concat();
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_SECRETS_TOKEN", "synthetic-secrets-token")],
        &args,
    );

    let deadline = Instant::now() + Duration::from_secs(40);
    let read = loop {
        let read = item(&core, goal.0).await;
        if read["goal"]["decisions"]
            .as_array()
            .is_some_and(|decisions| !decisions.is_empty())
        {
            break read;
        }
        assert!(Instant::now() < deadline, "the session wrote no decision");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let data = json!({"action": "add", "title": "newsletter", "fields": ["password"], "vault": "test-vault"});
    assert_eq!(result(&magpie, "call_add"), data);
    assert_eq!(
        read["goal"]["decisions"],
        json!([{"sentence": null, "data": data, "origin": "agent", "tier": 2}])
    );
    assert_eq!(read["goal"]["decided"], json!([]));
}
