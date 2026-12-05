//! A question nobody answers within `--question-limit` (lina#1429): its turn ends with no message, the question stays
//! as the person's to-do, and the answer, on the item or typed, starts a new turn. The answer to a to-do an agent opened
//! in its conversation starts one too (lina#1586), except a tick of empty text, which ends it and starts none
//! (lina#1830).

use std::fs;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::patch::folders;
use super::stop::runs;
use super::{alpha, client, data, events, frames, history, log, post, read, results, send};

const LIMIT: [&str; 2] = ["--question-limit", "1"];

/// The model asks which day with a clarify call that recommends Friday, then answers whatever comes next.
fn clarifies() -> Magpie {
    Magpie::start(vec![
        Reply::Calls(vec![(
            "call_clarify".into(),
            "clarify".into(),
            json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday"}),
        )]),
        Reply::Stream(vec!["Friday it is.".into()], None),
    ])
}

fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Sends a request with the session token: the response's status and JSON body.
async fn exchange(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// The person's open items.
async fn on_person(core: &Core) -> Vec<Value> {
    let url = format!("{}/work/items?on_person=true", api(core));
    let (status, listed) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    listed["items"].as_array().unwrap().clone()
}

async fn item(core: &Core, id: &Value) -> Value {
    let url = format!("{}/work/items/{}", api(core), id.as_str().unwrap());
    let (status, item) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    item
}

async fn answer(core: &Core, id: &Value, body: Value) -> (u16, Value) {
    let url = format!("{}/work/items/{}/answer", api(core), id.as_str().unwrap());
    exchange(client().post(url).json(&body)).await
}

/// The requests magpie got, once it got `count`.
async fn requests(magpie: &Magpie, count: usize) -> Vec<Request> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let sent = magpie.requests();
        if sent.len() >= count {
            return sent;
        }
        assert!(
            Instant::now() < deadline,
            "magpie got {} requests",
            sent.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The content of the last message a request carries, which must be the person's.
fn last_said(request: &Request) -> String {
    // A note of the step (such as the agent's open to-dos) follows the words it was sent.
    let last = request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| {
            !message["content"]
                .as_str()
                .is_some_and(|content| content.starts_with("[LINA note]"))
        })
        .unwrap()
        .clone();
    assert_eq!(last["role"], "user");
    last["content"].as_str().unwrap().to_owned()
}

/// The one card of the agent's conversation, as the app reads its history: a message with no text pointing at an item.
async fn card(core: &Core) -> Value {
    let history = history(core, "alpha").await;
    let cards: Vec<&Value> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["ref"]["kind"] == "item")
        .collect();
    assert_eq!(cards.len(), 1, "{history}");
    assert_eq!(cards[0]["role"], "assistant");
    assert_eq!(cards[0]["content"], "");
    cards[0].clone()
}

/// The turn that asked and was left unanswered, read whole; its question is the one open to-do.
async fn left_unanswered(core: &Core) -> (Vec<super::Frame>, Value) {
    let frames = post(core, "alpha", "Book the meeting.").await;
    let todos = on_person(core).await;
    assert_eq!(todos.len(), 1);
    (frames, todos[0].clone())
}

#[tokio::test]
async fn a_question_left_unanswered_ends_its_turn_and_stays_as_the_persons_todo() {
    let database = support::database("question_limit_ends");
    alpha(&database);
    let magpie = clarifies();
    let core = Core::start_with_args(&database, &magpie, &LIMIT);

    let (frames, todo) = left_unanswered(&core).await;

    let ended = events(&frames).join(" ");
    assert!(
        ended.ends_with("clarify.request run.completed done"),
        "{ended}"
    );
    assert!(data(&frames, "assistant.completed").is_empty());
    assert_eq!(todo["kind"], "todo");
    assert_eq!(todo["state"], "waiting");
    assert_eq!(todo["title"], "Which day?");
    assert_eq!(todo["agent"], "alpha");
    assert_eq!(todo["todo"]["options"], json!(["Monday", "Friday"]));
    assert_eq!(todo["todo"]["recommend"], "Friday");
    assert_eq!(card(&core).await["ref"]["id"], todo["id"]);
    let id = data(&frames, "clarify.request")[0]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let late = client()
        .post(format!("{}/clarify/{id}", api(&core)))
        .json(&json!({"answer": "Friday"}));
    assert_eq!(exchange(late).await.0, 404);
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn a_judgement_question_left_unanswered_becomes_a_todo_that_is_a_judgement() {
    let database = support::database("question_limit_judgement");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Calls(vec![(
        "call_clarify".into(),
        "clarify".into(),
        json!({"question": "Pay the deposit?", "judgement": true}),
    )])]);
    let core = Core::start_with_args(&database, &magpie, &LIMIT);

    let (_, todo) = left_unanswered(&core).await;

    assert_eq!(todo["todo"]["judgement"], true);
}

/// The message of the turn an answer on a to-do's card queues.
fn answered_words(what: &str, said: &str) -> String {
    format!(
        "My answer to \"{what}\": {said}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer."
    )
}

#[tokio::test]
async fn answering_the_todo_as_recommended_starts_a_turn_that_carries_the_recommendation() {
    let database = support::database("question_limit_answer");
    alpha(&database);
    let magpie = clarifies();
    let core = Core::start_with_args(&database, &magpie, &LIMIT);
    let (_, todo) = left_unanswered(&core).await;

    let (status, answered) = answer(&core, &todo["id"], json!({"rest": "as_recommended"})).await;

    assert_eq!(status, 200);
    assert_eq!(answered["items"][0]["id"], todo["id"]);
    let sent = requests(&magpie, 2).await;
    assert!(
        last_said(&sent[1]).ends_with(&answered_words("Which day?", "Friday")),
        "{}",
        last_said(&sent[1])
    );
    let done = item(&core, &todo["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answer"], "Friday");
    assert_eq!(done["todo"]["answered_by"], "person");
}

#[tokio::test]
async fn a_message_typed_after_the_limit_answers_the_todo_and_opens_the_turn() {
    let database = support::database("question_limit_typed");
    alpha(&database);
    let magpie = clarifies();
    let core = Core::start_with_args(&database, &magpie, &LIMIT);
    let (_, todo) = left_unanswered(&core).await;

    let typed = post(&core, "alpha", "Friday, please.").await;

    let ended = events(&typed).join(" ");
    assert!(ended.ends_with("run.completed done"), "{ended}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert!(last_said(&sent[1]).ends_with("\n\nFriday, please."));
    let done = item(&core, &todo["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answer"], "Friday, please.");
    assert_eq!(done["todo"]["answered_by"], "person");
}

#[tokio::test]
async fn an_approval_given_on_its_todo_lets_the_repeated_call_run_unasked() {
    let database = support::database("question_limit_approval");
    alpha(&database);
    let log = log("question_limit_approval");
    let arguments = json!({"approve": "Send the weekly report.", "log": log});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_probe".into(),
            "probe".into(),
            arguments.clone(),
        )]),
        Reply::Calls(vec![("call_again".into(), "probe".into(), arguments)]),
        Reply::Stream(vec!["Sent.".into()], None),
    ]);
    let core = Core::launch(&database, &magpie, &[("LINA_CORE_PROBE", "1")], &LIMIT);
    let before = now();
    let mut stream = send(&core, "alpha", "Send the report.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, None).await;
    let after = now();

    let frames = frames(&body);
    let expires = data(&frames, "approval.request")[0]["expires_at"]
        .as_f64()
        .unwrap();
    assert!(before + 0.5 < expires && expires < after + 1.5, "{expires}");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0]["title"], "Send the weekly report.");
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
    assert!(todos[0]["todo"].get("recommend").is_none());
    assert_eq!(todos[0]["todo"]["judgement"], true);
    assert_eq!(card(&core).await["ref"]["id"], todos[0]["id"]);
    assert_eq!(runs(&log), 0);

    let (status, _) = answer(&core, &todos[0]["id"], json!({"option": "approve"})).await;

    assert_eq!(status, 200);
    let sent = requests(&magpie, 3).await;
    assert_eq!(runs(&log), 1);
    assert_eq!(
        results(&sent[2].body).last().unwrap(),
        &("call_again".to_owned(), r#"{"ran":true}"#.to_owned())
    );
}

/// The person's one open to-do, once there is one.
async fn opened(core: &Core) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let [todo] = &on_person(core).await[..] {
            return todo.clone();
        }
        assert!(Instant::now() < deadline, "no to-do opened");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_late_approval_is_kept_when_the_round_skips_its_call() {
    let database = support::database("question_limit_kept");
    alpha(&database);
    let log = log("question_limit_kept");
    let arguments = json!({"approve": "Send the weekly report.", "log": log});
    let probe = |id: &str| (id.to_owned(), "probe".to_owned(), arguments.clone());
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![probe("call_probe")]),
        Reply::Calls(vec![
            probe("call_again"),
            (
                "call_clarify".into(),
                "clarify".into(),
                json!({"question": "Which day?"}),
            ),
        ]),
        Reply::Calls(vec![probe("call_third")]),
        Reply::Stream(vec!["Sent.".into()], None),
    ]);
    let core = Core::launch(&database, &magpie, &[("LINA_CORE_PROBE", "1")], &LIMIT);
    post(&core, "alpha", "Send the report.").await;
    let approval = opened(&core).await;
    assert_eq!(
        answer(&core, &approval["id"], json!({"option": "approve"}))
            .await
            .0,
        200
    );
    let question = opened(&core).await;
    assert_eq!(question["title"], "Which day?");
    assert!(question["todo"].get("recommend").is_none());
    assert_eq!(runs(&log), 0);

    let (status, _) = answer(&core, &question["id"], json!({"text": "Friday"})).await;

    assert_eq!(status, 200);
    let sent = requests(&magpie, 4).await;
    assert_eq!(runs(&log), 1);
    assert_eq!(
        results(&sent[3].body).last().unwrap(),
        &("call_third".to_owned(), r#"{"ran":true}"#.to_owned())
    );
}

#[tokio::test]
async fn an_approval_given_on_its_todo_is_for_the_summary_the_person_saw() {
    let database = support::database("question_limit_summary");
    alpha(&database);
    let (workdir, home) = folders(&database, "question_limit_summary");
    let file = workdir.join("AGENTS.md");
    let write = |id: &str| {
        Reply::Calls(vec![(
            id.to_owned(),
            "write_file".to_owned(),
            json!({"path": "AGENTS.md", "content": "new\n"}),
        )])
    };
    let magpie = Magpie::start(vec![
        write("call_write"),
        write("call_again"),
        Reply::Stream(vec!["Written.".into()], None),
    ]);
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    let core = Core::launch(&database, &magpie, &vars, &LIMIT);
    post(&core, "alpha", "Write the rules.").await;
    let todo = opened(&core).await;
    assert_eq!(todo["title"], "write_file: create AGENTS.md (4 bytes)");
    fs::write(&file, "mine\n").unwrap();

    let (status, _) = answer(&core, &todo["id"], json!({"option": "approve"})).await;

    assert_eq!(status, 200);
    let asked = opened(&core).await;
    assert_eq!(asked["title"], "write_file: overwrite AGENTS.md (4 bytes)");
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine\n");
}

#[tokio::test]
async fn the_answer_to_a_todo_the_agent_opened_reaches_the_agent() {
    let database = support::database("own_todo_answer");
    alpha(&database);
    let arguments = json!({"what": "Which venue?", "why": "The booking waits on it.", "recommend": "Hall",
        "options": ["Hall", "Garden"]});
    let mut asked = 0;
    // The answer turn closes the to-do all the same, by the id its own todo_open returned.
    let magpie = Magpie::answering(move |request| {
        asked += 1;
        match asked {
            1 => Reply::Calls(vec![(
                "call_todo".into(),
                "todo_open".into(),
                arguments.clone(),
            )]),
            2 => Reply::Stream(vec!["I asked you.".into()], None),
            3 => {
                let opened: Value = serde_json::from_str(&results(&request.body)[0].1).unwrap();
                Reply::Calls(vec![(
                    "call_close".into(),
                    "todo_close".into(),
                    json!({"todo": opened["todo"], "answer": "Hall", "source": "this_turn"}),
                )])
            }
            _ => Reply::Stream(vec!["Garden it is.".into()], None),
        }
    });
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Book the party.").await;
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1);

    let (status, _) = answer(&core, &todos[0]["id"], json!({"option": "Garden"})).await;

    assert_eq!(status, 200);
    let sent = requests(&magpie, 4).await;
    assert!(
        last_said(&sent[2]).ends_with(&answered_words("Which venue?", "Garden")),
        "{}",
        last_said(&sent[2])
    );
    let (call, result) = results(&sent[3].body).pop().unwrap();
    assert_eq!(call, "call_close");
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["already_ended"], todos[0]["id"], "{result}");
    assert_eq!(result["answer"], "Garden", "{result}");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let history = history(&core, "alpha").await;
        let last = history["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        if last["role"] == "assistant" && last["content"] == "Garden it is." {
            let marked: Vec<&Value> = history["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message.get("answers").is_some())
                .collect();
            assert_eq!(marked.len(), 1, "{history}");
            assert_eq!(marked[0]["role"], "user");
            assert_eq!(marked[0]["answers"], todos[0]["id"]);
            break;
        }
        assert!(Instant::now() < deadline, "{history}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const VENUE: &str = "Which venue?";

fn opens_a_todo() -> Magpie {
    Magpie::start(vec![
        Reply::Calls(vec![(
            "call_todo".into(),
            "todo_open".into(),
            json!({"what": VENUE, "why": "The booking waits on it."}),
        )]),
        Reply::Stream(vec!["I asked you.".into()], None),
        Reply::Stream(vec!["Noted.".into()], None),
    ])
}

async fn asked_about(name: &str) -> (Magpie, Core, Value, usize) {
    let database = support::database(name);
    alpha(&database);
    let magpie = opens_a_todo();
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Book the party.").await;
    let todo = opened(&core).await;
    let asked = magpie.requests().len();
    (magpie, core, todo, asked)
}

#[tokio::test]
async fn a_tick_on_a_todo_the_agent_opened_writes_no_row_and_asks_nothing() {
    let (magpie, core, todo, asked) = asked_about("own_todo_tick").await;
    let before = history(&core, "alpha").await;

    let (status, _) = answer(&core, &todo["id"], json!({"text": ""})).await;

    assert_eq!(status, 200);
    assert_eq!(
        history(&core, "alpha").await["messages"],
        before["messages"]
    );
    assert_eq!(magpie.requests().len(), asked);
    let done = item(&core, &todo["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answered_by"], "person");
    assert_eq!(done["todo"]["answer"], "");
}

#[tokio::test]
async fn words_on_a_todo_the_agent_opened_ask_the_model_once() {
    let (magpie, core, todo, asked) = asked_about("own_todo_words").await;

    let (status, _) = answer(&core, &todo["id"], json!({"text": "The garden"})).await;

    assert_eq!(status, 200);
    let sent = requests(&magpie, asked + 1).await;
    assert_eq!(sent.len(), asked + 1);
    assert!(
        last_said(&sent[asked]).ends_with(&answered_words(VENUE, "The garden")),
        "{}",
        last_said(&sent[asked])
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let history = history(&core, "alpha").await;
        let last = history["messages"].as_array().unwrap().last().unwrap();
        if last["role"] == "assistant" && last["content"] == "Noted." {
            assert_eq!(magpie.requests().len(), asked + 1);
            let marked: Vec<&Value> = history["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message.get("answers").is_some())
                .collect();
            assert_eq!(marked.len(), 1, "{history}");
            assert_eq!(marked[0]["answers"], todo["id"]);
            break;
        }
        assert!(Instant::now() < deadline, "{history}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
