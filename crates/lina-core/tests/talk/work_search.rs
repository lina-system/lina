//! search finds a goal, a to-do and a decision of the work record from another agent's conversation (lina#1411).
//! None of them is in a system message.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::Database;

use super::{alpha, owner, post, results};

const TOKEN: &str = "zephyrquill";

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
}

fn result_of(body: &Value, id: &str) -> Value {
    let content = results(body)
        .into_iter()
        .find(|(call, _)| call == id)
        .map(|(_, content)| content)
        .unwrap_or_else(|| panic!("no result of {id}"));
    serde_json::from_str(&content).unwrap()
}

fn systems_omit(magpie: &Magpie) {
    let requests = magpie.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        let message = &request.body["messages"][0];
        assert_eq!(message["role"], "system");
        let content = message["content"].as_str().unwrap();
        assert!(!content.contains(TOKEN), "a system message holds {TOKEN}");
    }
}

#[tokio::test]
async fn work_search_from_another_agent_finds_the_goal_the_todo_and_the_decision() {
    let database = support_database();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call(
            "call_goal",
            "goal_open",
            json!({"title": TOKEN, "purpose": "the bed should last", "direction": "hold it"}),
        )]),
        Reply::Calls(vec![call(
            "call_todo",
            "todo_open",
            json!({"what": TOKEN, "why": "needed"}),
        )]),
        said("Opened."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Open a goal and a to-do.").await;
    assert_eq!(magpie.requests().len(), 3);
    systems_omit(&magpie);
    let opened = result_of(&magpie.requests()[1].body, "call_goal");
    let asked = result_of(&magpie.requests()[2].body, "call_todo");
    assert!(opened.get("error").is_none(), "{opened}");
    assert!(asked.get("error").is_none(), "{asked}");
    let goal = opened["goal"].as_str().unwrap().to_owned();
    let todo = asked["todo"].as_str().unwrap().to_owned();
    let decision: i64 = owner(&database)
        .await
        .query_one(
            "INSERT INTO work.decisions (goal_id, agent, sentence, origin)
             VALUES ($1, 'alpha', $2, 'agent')
             RETURNING decision_id",
            &[&uuid::Uuid::parse_str(&goal).unwrap(), &TOKEN],
        )
        .await
        .unwrap()
        .get(0);
    drop(core);

    let goal_ref = format!("goal:{goal}");
    let todo_ref = format!("todo:{todo}");
    let decision_ref = format!("decision:{decision}");
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_search", "search", json!({"query": TOKEN})),
            call("call_goal", "open", json!({"ref": goal_ref})),
            call("call_todo", "open", json!({"ref": todo_ref})),
            call("call_decision", "open", json!({"ref": decision_ref})),
            call(
                "call_missing",
                "open",
                json!({"ref": "goal:00000000-0000-0000-0000-000000000000"}),
            ),
            call("call_bad", "open", json!({"ref": "nope"})),
        ]),
        said("Found them."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "beta", "Look through the work record.").await;
    assert_eq!(magpie.requests().len(), 2);
    systems_omit(&magpie);

    let found = result_of(&magpie.requests()[1].body, "call_search");
    let hits = found["hits"].as_array().unwrap();
    let refs: Vec<&str> = hits
        .iter()
        .map(|hit| hit["ref"].as_str().unwrap())
        .collect();
    assert!(refs.contains(&goal_ref.as_str()), "{hits:?}");
    assert!(refs.contains(&todo_ref.as_str()), "{hits:?}");
    assert!(refs.contains(&decision_ref.as_str()), "{hits:?}");
    assert!(
        hits.iter()
            .all(|hit| matches!(hit["kind"].as_str(), Some("goal" | "todo" | "decision"))),
        "{hits:?}"
    );

    let goal_text = result_of(&magpie.requests()[1].body, "call_goal");
    let todo_text = result_of(&magpie.requests()[1].body, "call_todo");
    let decision_text = result_of(&magpie.requests()[1].body, "call_decision");
    assert_eq!(goal_text["text"], format!("{TOKEN} hold it"));
    assert_eq!(goal_text["kind"], "goal");
    assert_eq!(goal_text["grade"], "agent");
    assert!(goal_text["next"].is_null());
    assert_eq!(todo_text["text"], format!("{TOKEN} needed"));
    assert_eq!(todo_text["kind"], "todo");
    assert_eq!(todo_text["grade"], "agent");
    assert_eq!(decision_text["text"], TOKEN);
    assert_eq!(decision_text["kind"], "decision");
    assert_eq!(decision_text["grade"], "agent");

    let missing = result_of(&magpie.requests()[1].body, "call_missing");
    assert!(
        missing["error"].as_str().unwrap().contains("not readable"),
        "{missing}"
    );
    let bad = result_of(&magpie.requests()[1].body, "call_bad");
    let error = bad["error"].as_str().unwrap();
    assert!(error.contains("not a reference"), "{bad}");
    assert!(error.contains("goal:"), "{bad}");
    assert!(error.contains("todo:"), "{bad}");
    assert!(error.contains("decision:"), "{bad}");
    drop(core);
}

fn support_database() -> Database {
    let database = crate::support::database("talk_work_search");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    database
}
