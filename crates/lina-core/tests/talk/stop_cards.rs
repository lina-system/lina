//! A stop of a turn on the engine while a card one of its calls opened waits (lina#305): the card no longer waits, and
//! an answer sent for it afterwards is refused, so an approve gives no grant and words start no turn. The next turn
//! tells the model that the question is withdrawn.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};
use serde_json::{Value, json};

use super::{
    alpha, client, events, frames, heard, in_scratch, owner, post, read, requests, results, send,
    stop, turns,
};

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

/// The cards that wait for the person.
async fn waiting(core: &Core) -> Vec<Value> {
    item(format!("{}?on_person=true", work(core))).await["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// The status and the error code of an answer sent for the card.
async fn answer(core: &Core, card: &Value, body: Value) -> (u16, Value) {
    let response = client()
        .post(format!(
            "{}/{}/answer",
            work(core),
            card["id"].as_str().unwrap()
        ))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap();
    (status, body["error"]["code"].clone())
}

/// The model makes `call`, which becomes a card, and the person stops the turn while its next answer streams: the
/// card as it waited, and the scripted model with `after` still to say.
async fn stopped(
    name: &str,
    call: (String, String, Value),
    after: Vec<Reply>,
) -> (Database, Magpie, Core, Value) {
    let database = support::database(name);
    alpha(&database);
    let mut replies = vec![
        Reply::Calls(vec![call]),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
    ];
    replies.extend(after);
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Tidy the folder.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("an answer")).await;
    let cards = waiting(&core).await;
    assert_eq!(cards.len(), 1, "{cards:?}");

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    read(&mut stream, &mut body, None).await;
    let ended = events(&frames(&body)).join(" ");
    assert!(ended.ends_with("run.cancelled done"), "{ended}");
    assert_eq!(turns(&database).await, ["interrupted"]);
    (database, magpie, core, cards[0].clone())
}

/// The card after the stop: ended by the core with no answer, and no card waits.
async fn closed(core: &Core, card: &Value) {
    assert_eq!(waiting(core).await, Vec::<Value>::new());
    let ended = item(format!("{}/{}", work(core), card["id"].as_str().unwrap())).await;
    assert_eq!(ended["state"], "done", "{ended}");
    assert_eq!(ended["todo"]["answered_by"], "core", "{ended}");
    assert!(ended["todo"]["answer"].is_null(), "{ended}");
}

#[tokio::test]
async fn a_stop_closes_the_approval_card_and_a_late_approve_gives_no_grant() {
    // A command the danger rules ask about. Run, it would say so in `ran`, in its scratch folder.
    let command = r#"find . -maxdepth 1 -name no-such-file -delete; echo run >> "$TMPDIR/ran""#;
    let call = |id: &str| {
        (
            id.to_owned(),
            "bash".to_owned(),
            json!({"command": command}),
        )
    };
    let (database, magpie, core, card) = stopped(
        "talk_stop_approval_card",
        call("call_find"),
        // After the stop the model makes the same command once more.
        vec![
            Reply::Calls(vec![call("call_again")]),
            Reply::Stream(vec!["I asked again.".into()], None),
        ],
    )
    .await;
    assert_eq!(card["todo"]["options"], json!(["approve", "reject"]));

    closed(&core, &card).await;
    assert_eq!(
        answer(&core, &card, json!({"option": "approve"})).await,
        (409, json!("not_open"))
    );
    let grants: i64 = owner(&database)
        .await
        .query_one("SELECT count(*) FROM memory.call_grants", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(grants, 0);
    assert_eq!(turns(&database).await, ["interrupted"]);

    let next = post(&core, "alpha", "Go on.").await;

    assert_eq!(events(&next).last(), Some(&"done"));
    // The command did not run on the old card's yes: it asks again, with a card of its own.
    let answered = results(&magpie.requests().last().unwrap().body);
    let (id, result) = answered.last().unwrap();
    assert_eq!(id, "call_again");
    assert!(
        result.contains("This call did not run: it needs the person's yes."),
        "{result}"
    );
    assert!(!in_scratch(&core.home, "ran").is_some_and(|ran| ran.exists()));
    let again = waiting(&core).await;
    assert_eq!(again.len(), 1, "{again:?}");
    assert_ne!(again[0]["id"], card["id"]);
}

#[tokio::test]
async fn a_stop_closes_the_question_card_and_a_late_answer_reaches_no_model() {
    let (database, magpie, core, card) = stopped(
        "talk_stop_question_card",
        (
            "call_ask".into(),
            "clarify".into(),
            json!({"question": "Which day?"}),
        ),
        Vec::new(),
    )
    .await;
    assert_eq!(card["title"], "Which day?");

    closed(&core, &card).await;
    assert_eq!(
        answer(&core, &card, json!({"text": "Friday"})).await,
        (409, json!("not_open"))
    );
    // The refused answer started no turn, so the model got the stopped turn's two requests and no more.
    assert_eq!(turns(&database).await, ["interrupted"]);
    assert_eq!(magpie.requests().len(), 2);
}

/// The notes of the turn `turn` opened, as the model read them in the request numbered `request`.
fn notes(magpie: &Magpie, request: usize, turn: &[super::Frame]) -> String {
    let sent = requests(magpie);
    heard(
        sent[request].last().unwrap(),
        &turn[1].data["user_message"]["content"],
    )
}

#[tokio::test]
async fn the_turn_after_a_stop_tells_the_model_the_question_is_withdrawn() {
    let (_database, magpie, core, _card) = stopped(
        "talk_stop_card_withdrawn",
        (
            "call_ask".into(),
            "clarify".into(),
            json!({"question": "Which day?"}),
        ),
        vec![
            Reply::Stream(vec!["Noted.".into()], None),
            Reply::Stream(vec!["Yes.".into()], None),
        ],
    )
    .await;

    let next = post(&core, "alpha", "Never mind.").await;

    assert_eq!(events(&next).last(), Some(&"done"));
    // The call's own result still says an answer comes; the turn's notes say none does.
    let told = notes(&magpie, 2, &next);
    assert!(
        told.contains("they are withdrawn, no answer to them will come")
            && told.ends_with("\n- Which day?"),
        "{told}"
    );

    // Told once: a turn after one that was not stopped says nothing of it.
    let later = post(&core, "alpha", "Are you there?").await;

    assert!(!notes(&magpie, 3, &later).contains("withdrawn"));
}
