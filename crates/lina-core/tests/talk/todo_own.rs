use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::{alpha, client, history, post, results};

const WHAT: &str = "Call the plumber";
const DUE: &str = "2026-12-18";
const REFUSAL: &str =
    "a to-do on the person's list takes no choices, recommendation, judgement or task";
const NEEDS_WHY: &str = "a to-do needs what and why: it is recorded only with its reason";
const OFFERED: &str = concat!(
    "Put a to-do on the person: a decision, an answer or an action only they can give. It is the only way to ask the person something that outlives this turn. Always give the reason. Set `recommend` when you have real ground for it, and leave it out when you do not. A decision you already keep open with the same choices is not opened again until you say which it is. The same what as a to-do you keep open, or closed with no answer from the person, changes that to-do in place. Tell the person the recommendation as your own, with its reason, or not at all, never as something this tool asked for.",
    " When the person asked for this on their list, set own true and leave out the reason, the choices, the recommendation and judgement; a due day they said as tomorrow is taken from the day line of the prompt."
);

#[tokio::test]
async fn the_person_s_date_lands_on_their_own_list() {
    let database = support::database("talk_own_for_a_day");
    alpha(&database);
    let magpie = Magpie::start(vec![
        call(
            "call_open",
            json!({"what": WHAT, "own": true, "due": DUE, "recommend": "   "}),
        ),
        Reply::Stream(vec!["On your list.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Add calling the plumber for the 18th.").await;

    let tool = offered(&magpie);
    assert_eq!(tool["description"], OFFERED);
    assert_eq!(tool["parameters"]["required"], json!(["what"]));
    assert_eq!(
        tool["parameters"]["properties"]["own"],
        json!({
            "type": "boolean",
            "description": "True when the person asked for this on their list"
        })
    );

    let opened = result_of(&magpie, "call_open");
    assert!(opened.get("error").is_none(), "{opened}");
    let id = opened["todo"].as_str().unwrap();
    let read = item(&core, id).await;
    assert_eq!(read["on_person"], true);
    assert_eq!(read["due"], DUE);
    assert_eq!(read["goal_id"], Value::Null);
    assert_eq!(read["task_id"], Value::Null);
    assert_eq!(read["todo"]["opened_by"], "person");
    assert_eq!(read["todo"]["judgement"], false);
    assert!(read["todo"].get("recommend").is_none(), "{read}");
    assert_eq!(read["todo"]["options"], json!([]));
    assert_eq!(read["todo"]["reason"], "");
    assert_eq!(on_person(&core).await.len(), 1);

    let card = card_for(&core, id).await;
    assert_eq!(card["role"], "assistant");
    assert_eq!(card["content"], "");
}

#[tokio::test]
async fn a_decision_on_the_person_s_list_is_refused_and_writes_nothing() {
    let database = support::database("talk_own_no_decision");
    alpha(&database);
    let own = json!({"what": WHAT, "own": true, "due": DUE});
    let mut judged = own.clone();
    judged["judgement"] = json!(true);
    let mut choices = own.clone();
    choices["options"] = json!(["Morning", "Afternoon"]);
    let mut recommended = own.clone();
    recommended["recommend"] = json!("Morning");
    let mut same = own.clone();
    same["same_as"] = json!("3f1c2a4b-5d6e-4789-a012-3456789abcde");
    let mut another = own.clone();
    another["different"] = json!(true);
    let mut task = own;
    task["task"] = json!(1);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            ("call_judgement".into(), "todo_open".into(), judged),
            ("call_options".into(), "todo_open".into(), choices),
            ("call_recommend".into(), "todo_open".into(), recommended),
            ("call_same".into(), "todo_open".into(), same),
            ("call_different".into(), "todo_open".into(), another),
            ("call_task".into(), "todo_open".into(), task),
        ]),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Add calling the plumber for the 18th.").await;

    for id in [
        "call_judgement",
        "call_options",
        "call_recommend",
        "call_same",
        "call_different",
        "call_task",
    ] {
        let result = result_of(&magpie, id);
        assert_eq!(result["error"], REFUSAL, "{id}: {result}");
    }
    assert!(on_person(&core).await.is_empty());
}

#[tokio::test]
async fn a_to_do_with_no_own_and_no_why_is_still_refused() {
    let database = support::database("talk_own_needs_why");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            (
                "call_omitted".into(),
                "todo_open".into(),
                json!({"what": WHAT, "due": DUE}),
            ),
            (
                "call_blank".into(),
                "todo_open".into(),
                json!({"what": WHAT, "why": "   "}),
            ),
        ]),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Add calling the plumber.").await;

    for id in ["call_omitted", "call_blank"] {
        let result = result_of(&magpie, id);
        assert_eq!(result["error"], NEEDS_WHY, "{id}: {result}");
    }
    assert!(on_person(&core).await.is_empty());
}

#[tokio::test]
async fn an_agent_to_do_stays_when_the_person_adds_the_same_what() {
    let database = support::database("talk_own_beside");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let kept = open_agent(&store, WHAT).await;
    let magpie = Magpie::start(vec![
        call("call_open", json!({"what": WHAT, "own": true, "due": DUE})),
        Reply::Stream(vec!["On your list.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Add calling the plumber for the 18th.").await;

    let opened = result_of(&magpie, "call_open");
    let id = opened["todo"].as_str().unwrap();
    assert_ne!(id, kept.to_string());
    let items = on_person(&core).await;
    assert_eq!(items.len(), 2, "{items:?}");
    let agent = items
        .iter()
        .find(|item| item["id"] == kept.to_string())
        .unwrap();
    let person = item(&core, id).await;
    assert_eq!(agent["todo"]["opened_by"], "agent");
    assert_eq!(agent["todo"]["reason"], "The pipes wait.");
    assert_eq!(agent["due"], Value::Null);
    assert_eq!(person["todo"]["opened_by"], "person");
    assert_eq!(person["todo"]["judgement"], false);
    assert_eq!(person["due"], DUE);
    assert_eq!(person["on_person"], true);
    assert!(person["todo"].get("recommend").is_none(), "{person}");
    assert_eq!(person["todo"]["options"], json!([]));
}

fn call(id: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), "todo_open".into(), arguments)])
}

fn offered(magpie: &Magpie) -> Value {
    magpie
        .requests()
        .into_iter()
        .find_map(|request| {
            request.body["tools"].as_array().and_then(|tools| {
                tools
                    .iter()
                    .find(|tool| tool["function"]["name"] == "todo_open")
                    .map(|tool| tool["function"].clone())
            })
        })
        .expect("todo_open was not offered")
}

fn result_of(magpie: &Magpie, id: &str) -> Value {
    let content = magpie
        .requests()
        .into_iter()
        .find_map(|request| {
            results(&request.body)
                .into_iter()
                .find(|(call, _)| call == id)
                .map(|(_, content)| content)
        })
        .unwrap_or_else(|| panic!("no result of {id}"));
    serde_json::from_str(&content).unwrap()
}

async fn open_agent(store: &Store, what: &str) -> Uuid {
    store
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &AgentId::new("alpha"),
                NewTodo {
                    goal: None,
                    task: None,
                    what,
                    why: "The pipes wait.",
                    recommend: "",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap()
        .0
}

async fn on_person(core: &Core) -> Vec<Value> {
    let url = format!(
        "{}/work/items?on_person=true",
        core.agents.strip_suffix("/agents").unwrap()
    );
    let response = client()
        .get(url)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json::<Value>().await.unwrap()["items"]
        .as_array()
        .unwrap()
        .clone()
}

async fn item(core: &Core, id: &str) -> Value {
    let url = format!(
        "{}/work/items/{id}",
        core.agents.strip_suffix("/agents").unwrap()
    );
    let response = client()
        .get(url)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

async fn card_for(core: &Core, id: &str) -> Value {
    let history = history(core, "alpha").await;
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["ref"]["kind"] == "item" && message["ref"]["id"] == id)
        .unwrap_or_else(|| panic!("{history}"))
        .clone()
}
