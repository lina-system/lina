//! A message the person sends while a turn on the engine runs (lina#1393): it steers that turn at its next step, also
//! while the final answer streams, and a message typed while a card is open is taken as words, never as a yes. What
//! the core's own loop does beyond this is held there, in tests/talk/not_on_engine.rs, each test with its issue.

use std::fs;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{
    absent, alpha, client, data, events, frames, heard, history, post, read, requests, results,
    said, send, stored, text_of, workdir,
};

/// Returns once `ready` holds, within 30 seconds.
async fn until(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Sends a message while the first turn runs and reads its stream to its `talk.started`.
async fn steer(core: &Core, message: &str) -> (reqwest::Response, String) {
    let mut stream = send(core, "alpha", message).await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("event: talk.started")).await;
    (stream, body)
}

/// The stored content of the history's message with this id.
fn content(history: &Value, id: &Value) -> Value {
    said(history)
        .into_iter()
        .find(|(said, ..)| said == id)
        .unwrap_or_else(|| panic!("no {id} in the history"))
        .2
}

#[tokio::test]
async fn a_message_sent_during_a_tool_round_steers_that_turn_at_its_next_step() {
    let database = support::database("talk_steer_round");
    alpha(&database);
    let (running, release) = (
        absent("talk_steer_round_running"),
        absent("talk_steer_round_release"),
    );
    // The command says when it runs, then runs until the test makes `release`.
    let command = format!(
        "touch '{}'; until [ -e '{}' ]; do sleep 0.05; done; echo released",
        running.display(),
        release.display()
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_wait".into(),
            "bash".into(),
            json!({"command": command}),
        )]),
        Reply::Stream(vec!["Changed course.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "Start the long job.").await;
    let mut first_body = String::new();
    until("the command never ran", || running.exists()).await;

    let (mut second, mut second_body) = steer(&core, "Do the short one instead.").await;
    // The steer's stream ends once the turn has stored it, and the turn says it to the engine next. A command let go
    // before that can end its round first, and the engine then answers the steer in a step of its own.
    read(&mut second, &mut second_body, None).await;
    fs::write(&release, "").unwrap();

    read(&mut first, &mut first_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    assert_eq!(
        events(&first),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done",
        ]
    );
    assert_eq!(events(&second), ["talk.started", "done"]);
    assert_eq!(second[0].data["delivery"], "steered");
    assert_eq!(stored(&database).await.0, ["complete"]);
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    assert!(
        steering
            .as_str()
            .unwrap()
            .ends_with("\n\nDo the short one instead."),
        "{steering}"
    );
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "user"]);
    assert_eq!(sent[1][..sent[0].len()], sent[0]);
    assert_eq!(sent[1][3]["tool_call_id"], "call_wait");
    // The command ran to its end: the model reads what it printed, then the steer.
    let printed = sent[1][3]["content"].as_str().unwrap();
    assert_eq!(printed.lines().next(), Some("released"), "{printed}");
    // A steer reaches the model as it is stored, with no notes before it.
    assert_eq!(json!(text_of(&sent[1][4])), steering);
    assert_eq!(sent[1][4]["role"], "user");
    let answer = &data(&first, "assistant.completed")[0];
    assert_eq!(answer["content"], "Changed course.");
}

#[tokio::test]
async fn a_message_sent_while_the_final_answer_streams_is_answered_in_that_turn() {
    let database = support::database("talk_steer_answer");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(vec!["First ".into(), "answer.".into()], gate),
        Reply::Stream(vec!["Second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;

    let (mut second, mut second_body) = steer(&core, "Second.").await;
    // Let go only once the turn has stored the steer: one it finds after the answer ended opens a turn of its own.
    read(&mut second, &mut second_body, None).await;
    release.send(()).unwrap();

    read(&mut first, &mut first_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    // No step of the turn is left, so the engine runs the message as the turn's next step: both answers are the
    // running turn's, where the core's own loop opened a second turn.
    assert_eq!(
        events(&first),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "assistant.completed",
            "run.completed",
            "done",
        ]
    );
    assert_eq!(events(&second), ["talk.started", "done"]);
    assert_eq!(second[0].data["delivery"], "steered");
    let answers: Vec<&Value> = data(&first, "assistant.completed")
        .into_iter()
        .map(|answer| &answer["content"])
        .collect();
    assert_eq!(answers, ["First answer.", "Second answer."]);
    assert_eq!(stored(&database).await.0, ["complete"]);
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].len(), sent[0].len() + 2);
    assert_eq!(sent[1][..sent[0].len()], sent[0]);
    assert_eq!(
        sent[1][sent[0].len()],
        json!({"role": "assistant", "content": "First answer."})
    );
    assert_eq!(json!(text_of(sent[1].last().unwrap())), steering);
    assert_eq!(sent[1].last().unwrap()["role"], "user");
}

/// The address of the core's work API.
fn work(core: &Core) -> String {
    format!(
        "{}/work/items",
        core.agents.strip_suffix("/agents").unwrap()
    )
}

/// What the work API answers at this address.
async fn item(address: String) -> Value {
    client()
        .get(address)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The one card that waits for the person.
async fn card(core: &Core) -> Value {
    let waiting = item(format!("{}?on_person=true", work(core))).await;
    let cards = waiting["items"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    cards[0].clone()
}

/// The model makes this call, which becomes a card and ends the turn, and the person types `text` with the card
/// open: the card as it was, the core, and the requests the model got, the last of them the typed message's.
async fn typed(
    name: &str,
    call: (String, String, Value),
    after: Vec<Reply>,
    text: &str,
) -> (Value, Core, Vec<Vec<Value>>) {
    let database = support::database(name);
    alpha(&database);
    let mut replies = vec![
        Reply::Calls(vec![call]),
        Reply::Stream(vec!["I asked.".into()], None),
    ];
    replies.extend(after);
    let count = replies.len();
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    let asked = post(&core, "alpha", "Book the room.").await;
    assert_eq!(asked.last().unwrap().event, "done");
    let card = card(&core).await;

    let answer = post(&core, "alpha", text).await;

    // The typed message is a turn of its own: on the engine no call waits in an open stream for it.
    let ended = events(&answer).join(" ");
    assert!(ended.ends_with("run.completed done"), "{ended}");
    assert_eq!(stored(&database).await.0, ["complete", "complete"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), count);
    heard(
        &sent[2][sent[1].len() + 1],
        &answer[1].data["user_message"]["content"],
    );
    (card, core, sent)
}

#[tokio::test]
async fn a_message_typed_while_a_question_is_open_is_its_answer() {
    let question = json!({"question": "Anything to bring?"});
    let (card, core, sent) = typed(
        "talk_steer_clarify",
        ("call_ask".into(), "clarify".into(), question),
        vec![Reply::Stream(vec!["Understood.".into()], None)],
        "The slides.",
    )
    .await;

    assert_eq!(card["title"], "Anything to bring?");
    // The model reads the words as the person's next message, after the question it asked.
    assert_eq!(sent[2][2]["tool_calls"][0]["id"], "call_ask");
    assert_eq!(sent[2][3]["tool_call_id"], "call_ask");
    // The card is answered with the words, and none is left.
    let answered = item(format!("{}/{}", work(&core), card["id"].as_str().unwrap())).await;
    assert_eq!(answered["state"], "done");
    assert_eq!(answered["todo"]["answer"], "The slides.");
    assert_eq!(answered["todo"]["answered_by"], "person");
    let waiting = item(format!("{}?on_person=true", work(&core))).await;
    assert_eq!(waiting["items"], json!([]));
}

#[tokio::test]
async fn a_message_typed_while_an_approval_is_open_keeps_the_call_from_running() {
    let log = absent("talk_steer_approval.log");
    // A command the danger rules ask about. Run, it would say so in `log`.
    let command = format!(
        "find . -maxdepth 1 -name no-such-file -delete; echo run >> '{}'",
        log.display()
    );
    let call = || {
        (
            "call_send".to_owned(),
            "bash".to_owned(),
            json!({"command": command}),
        )
    };
    let (card, core, sent) = typed(
        "talk_steer_approval",
        call(),
        // After the person's words the model tries the same command once more.
        vec![
            Reply::Calls(vec![call()]),
            Reply::Stream(vec!["I asked again.".into()], None),
        ],
        "Send it on Friday instead.",
    )
    .await;

    // Words are not a yes: the command sent again does not run, and asks again.
    let refused = results(&json!({"messages": sent[3]}));
    let (_, last) = refused.last().unwrap();
    assert!(
        last.contains("This call did not run: it needs the person's yes."),
        "{last}"
    );
    assert!(!log.exists());
    let old = item(format!("{}/{}", work(&core), card["id"].as_str().unwrap())).await;
    // The words end the card as its answer, and the command's new card waits.
    assert_eq!(old["state"], "done");
    assert_eq!(old["todo"]["answer"], "Send it on Friday instead.");
    let again = self::card(&core).await;
    assert_ne!(again["id"], card["id"]);
}

/// A message sent while a command runs keeps the call that waits behind it from starting: it did not run, and the model
/// reads the message next (lina#283).
#[tokio::test]
async fn a_steer_keeps_the_calls_not_yet_started_from_starting() {
    let database = support::database("talk_steer_calls");
    alpha(&database);
    let folder = workdir(&database, "talk_steer_calls");
    let marker = folder.join("marker");
    let _ = fs::remove_file(&marker);
    let (running, release) = (
        absent("talk_steer_calls_running"),
        absent("talk_steer_calls_release"),
    );
    let command = format!(
        "touch '{}'; until [ -e '{}' ]; do sleep 0.05; done; printf '%s%s\\n' rel eased",
        running.display(),
        release.display()
    );
    // A write waits for every earlier call that may touch its file, a command among them.
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            (
                "call_wait".into(),
                "bash".into(),
                json!({"command": command}),
            ),
            (
                "call_next".into(),
                "write".into(),
                json!({"path": marker.to_str().unwrap(), "content": "ran"}),
            ),
        ]),
        Reply::Stream(vec!["Reading your message.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "Run both.").await;
    let mut first_body = String::new();
    until("the command never ran", || running.exists()).await;

    let (mut second, mut second_body) = steer(&core, "Skip the second.").await;
    // Let go only once the turn has stored the steer, which it says to the engine next: a round that ends before
    // that starts the write.
    read(&mut second, &mut second_body, None).await;
    fs::write(&release, "").unwrap();
    read(&mut first, &mut first_body, None).await;

    assert!(!marker.exists(), "the write ran after the steer");
    let second = frames(&second_body);
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
    let answered = results(&magpie.requests()[1].body);
    assert_eq!(answered[1].0, "call_next");
    assert!(
        answered[1]
            .1
            .starts_with("Skipped due to queued user message"),
        "{}",
        answered[1].1
    );
    assert_eq!(json!(text_of(&sent[1][5])), steering);
}
