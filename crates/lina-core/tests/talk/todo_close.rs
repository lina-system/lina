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
                    opened_by: OpenedBy::Person,
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap()
}

/// The last call of the turn opened this one plain to-do, so the next message ends it with the person's words.
#[tokio::test]
async fn a_plain_to_do_is_answered_by_the_next_message() {
    let database = support::database("talk_plain_next");
    alpha(&database);
    let words = "The garden, please.";
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_open".into(),
            "todo_open".into(),
            plain("Which garden?"),
        )]),
        Reply::Stream(vec!["Which garden?".into()], None),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Book the party.").await;
    let open = on_person(&core).await;
    assert_eq!(open.len(), 1, "{open:?}");
    let id = open[0]["id"].clone();

    post(&core, "alpha", words).await;

    let closed = item(&core, id.as_str().unwrap()).await;
    assert_eq!(closed["todo"]["answer"], words);
    assert_eq!(closed["todo"]["note"], Value::Null);
    assert_eq!(closed["todo"]["answered_by"], "person");
    let marked = marked(&core).await;
    assert_eq!(marked.len(), 1, "{marked:?}");
    assert_eq!(marked[0]["role"], "user");
    assert_eq!(marked[0]["answers"], id);
    assert_eq!(magpie.requests().len(), 3);
    assert!(
        magpie.requests()[2].body.to_string().contains(words),
        "the turn did not run with the person's words"
    );
}

/// A message after that one does not end an open to-do. The agent's close stores the person's words.
#[tokio::test]
async fn a_later_message_is_recorded_by_todo_close() {
    let database = support::database("talk_plain_later");
    alpha(&database);
    let words = "The garden, please.";
    let paraphrase = "He chose the garden.";
    let mut step = 0;
    let magpie = Magpie::answering(move |request| {
        step += 1;
        match step {
            1 => Reply::Calls(vec![
                (
                    "call_open".into(),
                    "todo_open".into(),
                    plain("Which garden?"),
                ),
                ("call_list".into(), "skills_list".into(), json!({})),
            ]),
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
    assert!(marked(&core).await.is_empty());
}

/// Two plain to-dos opened in the last turn stay open. The core takes neither message as an answer.
#[tokio::test]
async fn two_plain_to_dos_opened_together_are_left_open() {
    let database = support::database("talk_plain_two");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            ("call_a".into(), "todo_open".into(), plain("Which garden?")),
            ("call_b".into(), "todo_open".into(), plain("Which day?")),
        ]),
        Reply::Stream(vec!["Both.".into()], None),
        Reply::Stream(vec!["Which one?".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Book the party.").await;
    assert_eq!(on_person(&core).await.len(), 2);

    post(&core, "alpha", "The garden, please.").await;

    let open = on_person(&core).await;
    assert_eq!(open.len(), 2, "{open:?}");
    assert!(open.iter().all(|todo| todo["todo"]["answer"].is_null()));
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
