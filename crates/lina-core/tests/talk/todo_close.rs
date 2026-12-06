//! A to-do the agent closes in the chat keeps the person's own words as its answer (lina#1662).

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, EndedBy, NewTodo, OpenedBy, Source};
use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::{alpha, client, history, post, results};

#[tokio::test]
async fn a_to_do_closed_in_the_chat_keeps_the_persons_words() {
    let database = support::database("talk_chat_answer");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let asked = open(&store, &agent, "Which garden?").await;
    let own = open(&store, &agent, "Ship the notes").await;
    let words = "The garden, please.";
    let paraphrase = "He chose the garden.";
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_close".into(),
            "todo_close".into(),
            json!({"todo": asked.0, "answer": paraphrase, "source": "this_turn"}),
        )]),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", words).await;

    let closed = item(&core, &asked.0.to_string()).await;
    assert_eq!(closed["todo"]["answer"], words);
    assert_eq!(closed["todo"]["note"], paraphrase);
    assert_eq!(closed["todo"]["answered_by"], "agent");
    assert_eq!(closed["todo"]["answer_source"], "this_turn");

    store
        .shared(async |transaction| {
            work::todo_close(
                transaction,
                own,
                None,
                EndedBy::Agent(Source::Evidence),
                Some("Shipped the notes."),
            )
            .await
        })
        .await
        .unwrap();
    let shipped = item(&core, &own.0.to_string()).await;
    assert_eq!(shipped["todo"]["answer"], Value::Null);
    assert_eq!(shipped["todo"]["note"], "Shipped the notes.");
}

async fn open(store: &Store, agent: &AgentId, what: &str) -> lina_core::work::TodoId {
    store
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                agent,
                NewTodo {
                    goal: None,
                    task: None,
                    what,
                    why: "",
                    recommend: "",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Person,
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap()
}

/// The last call of the turn opened a plain to-do. The person's next message is about something else, and the to-do
/// stays open with no answer (lina#1790).
#[tokio::test]
async fn the_next_message_does_not_end_a_plain_to_do() {
    let database = support::database("talk_plain_next");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_open".into(),
            "todo_open".into(),
            plain("Call the plumber tomorrow"),
        )]),
        Reply::Stream(vec!["I'll remind you.".into()], None),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Remind me to call the plumber tomorrow.").await;
    let open = on_person(&core).await;
    assert_eq!(open.len(), 1, "{open:?}");
    let id = open[0]["id"].as_str().unwrap().to_owned();

    post(&core, "alpha", "Go with the blue cover for the report.").await;

    let open = on_person(&core).await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0]["id"], id.as_str());
    assert_eq!(item(&core, &id).await["todo"]["answer"], Value::Null);
    assert!(marked(&core).await.is_empty());
}

/// The person's next message answers the plain to-do the last call opened. The agent closes it with `this_turn`, and
/// the to-do keeps the person's words.
#[tokio::test]
async fn the_agent_closes_a_plain_to_do_the_next_message_answers() {
    let database = support::database("talk_plain_later");
    alpha(&database);
    let words = "The garden, please.";
    let paraphrase = "They chose the garden.";
    let mut step = 0;
    let magpie = Magpie::answering(move |request| {
        step += 1;
        match step {
            1 => Reply::Calls(vec![(
                "call_open".into(),
                "todo_open".into(),
                plain("Which garden?"),
            )]),
            2 => Reply::Stream(vec!["Asked.".into()], None),
            3 => {
                let opened: Value = serde_json::from_str(
                    &results(&request.body)
                        .into_iter()
                        .find(|(id, _)| id == "call_open")
                        .unwrap()
                        .1,
                )
                .unwrap();
                Reply::Calls(vec![(
                    "call_close".into(),
                    "todo_close".into(),
                    json!({"todo": opened["todo"], "answer": paraphrase, "source": "this_turn"}),
                )])
            }
            _ => Reply::Stream(vec!["Noted.".into()], None),
        }
    });
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Book the party.").await;
    let open = on_person(&core).await;
    assert_eq!(open.len(), 1, "{open:?}");
    let id = open[0]["id"].as_str().unwrap().to_owned();

    post(&core, "alpha", words).await;

    let closed = item(&core, &id).await;
    assert_eq!(closed["todo"]["answer"], words);
    assert_eq!(closed["todo"]["note"], paraphrase);
    assert_eq!(closed["todo"]["answered_by"], "agent");
    assert_eq!(closed["todo"]["answer_source"], "this_turn");
    assert!(marked(&core).await.is_empty());
}

fn plain(what: &str) -> Value {
    json!({"what": what, "why": "It waits on the person.", "recommend": "Say which"})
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

async fn marked(core: &Core) -> Vec<Value> {
    history(core, "alpha")
        .await
        .get("messages")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter(|message| message.get("answers").is_some())
        .cloned()
        .collect()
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
