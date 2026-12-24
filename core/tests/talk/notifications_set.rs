//! Only the person's own typed order turns notifications on or off, and every client sees it (lina#1588).

use super::*;

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use futures_util::StreamExt as _;
use lina_core::scheduler::{RoutineChange, cron};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::server::{NO_OWNER, OTHER_ADDRESS, OWNER_ADDRESS, owner_args};

const OFF: &str = "Turn notifications off";

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// A turn in which the agent finds the tool, calls it and answers.
fn calls_it(id: &str, enabled: bool) -> [Reply; 3] {
    [
        call1(
            &format!("find_{id}"),
            "tool_search",
            json!({"query": "notifications_set"}),
        ),
        call1(id, "notifications_set", json!({"enabled": enabled})),
        says("Noted."),
    ]
}

/// A core whose owner device is the one at [`OWNER_ADDRESS`].
fn owned(db: &Database, m: &Magpie, dir: &Path) -> Core {
    let args = owner_args(dir);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Core::launch(db, m, &[("LINA_HOME", dir.to_str().unwrap())], &args)
}

async fn send_from(core: &Core, address: Option<&str>, body: Value) -> reqwest::Response {
    send_to(core, "alpha", address, body).await
}

async fn send_to(
    core: &Core,
    agent: &str,
    address: Option<&str>,
    body: Value,
) -> reqwest::Response {
    let mut request = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&body);
    if let Some(address) = address {
        request = request.header("x-forwarded-for", address);
    }
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), 200);
    response
}

/// Starts a routine of alpha that says `prompt`.
async fn run_routine(db: &Database, core: &Core, prompt: &str) {
    let change = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some(prompt),
        ..Default::default()
    };
    let now = DateTime::<Utc>::from(SystemTime::now());
    let agent = AgentId::new("alpha");
    let routine = cron::set(&store(db).await, &agent, "yearly", change, now)
        .await
        .unwrap()
        .unwrap();
    let run = client()
        .post(format!(
            "{}/agents/alpha/automations/{}/run",
            api(core),
            routine.0
        ))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(run.status(), 200);
}

/// Turns the switch as the app does, from the owner's device.
async fn switch_in_app(core: &Core, enabled: bool) {
    let url = format!("{}/settings", api(core));
    let current = client()
        .get(&url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    let written = client()
        .patch(&url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .header("if-match", current.headers()["etag"].clone())
        .json(&json!({"notifications": {"enabled": enabled}}))
        .send()
        .await
        .unwrap();
    assert_eq!(written.status(), 200, "{}", written.text().await.unwrap());
}

/// Queues the owner's `draft` at `path` behind a turn that waits for `release`, runs `meanwhile`, edits the draft into
/// [`OFF`] from the device at `editor` and lets both turns end.
async fn edited_into_the_order(
    core: &Core,
    editor: &str,
    path: &str,
    mut draft: Value,
    release: std::sync::mpsc::Sender<()>,
    meanwhile: impl Future<Output = ()>,
) {
    let mut running = send_from(core, Some(OWNER_ADDRESS), typed("How was your day?")).await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;

    draft["after_this"] = json!(true);
    let post = |address: &str, url: String, body: Value| {
        client()
            .post(url)
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", address)
            .json(&body)
            .send()
    };
    let mut queued = post(OWNER_ADDRESS, format!("{}{path}", api(core)), draft)
        .await
        .unwrap();
    assert_eq!(queued.status(), 200);
    let mut queued_body = String::new();
    read(&mut queued, &mut queued_body, Some("event: talk.started")).await;
    let message = vs(&frames(&queued_body)[0].data, "message_id").to_owned();
    let edit = |op: &str, body: Value| {
        post(
            editor,
            format!("{}/alpha/talk/messages/{message}/edit/{op}", core.agents),
            body,
        )
    };
    let held = edit("hold", json!({"edit_id": message})).await.unwrap();
    assert_eq!(held.status(), 200, "{}", held.text().await.unwrap());
    meanwhile.await;
    let saved = edit(
        "save",
        json!({"edit_id": message, "parts": [{"type": "text", "text": OFF}]}),
    )
    .await
    .unwrap();
    assert_eq!(saved.status(), 200, "{}", saved.text().await.unwrap());

    release.send(()).unwrap();
    read(&mut running, &mut body, None).await;
    done(&frames(&body));
    read(&mut queued, &mut queued_body, None).await;
    done(&frames(&queued_body));
}

async fn say_from(core: &Core, address: Option<&str>, body: Value) {
    done(&frames(&whole(send_from(core, address, body).await).await));
}

/// What the call `id` answered.
fn told(m: &Magpie, id: &str) -> Value {
    let sent = m.requests();
    let text = sent
        .iter()
        .flat_map(|request| results(&request.body))
        .find_map(|(call, text)| (call == id).then_some(text))
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&text).unwrap()
}

/// The switch as any client reads it, with the number of settings revisions and of the `settings` events clients get.
async fn switch(db: &Database, core: &Core) -> (Value, i64, i64) {
    let read = get_json(core, "/settings").await;
    (
        read["settings"]["notifications"]["enabled"].clone(),
        db_cnt(db, "public.settings").await,
        db_cnt(
            db,
            "public.events WHERE source = 'settings' AND kind <> 'ordered'",
        )
        .await,
    )
}

/// An open event stream, past its first frame: every later change comes on it.
async fn listening(core: &Core) -> Socket {
    let mut request = format!("{}/events", api(core).replacen("http", "ws", 1))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("x-lina-token", TOKEN.parse().unwrap());
    let mut socket = connect_async(request).await.unwrap().0;
    socket.next().await.unwrap().unwrap();
    socket
}

async fn settings_event(socket: &mut Socket) -> Value {
    let event = async {
        loop {
            let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
                continue;
            };
            let frame: Value = serde_json::from_str(&text).unwrap();
            let events = frame["events"].as_array().cloned().unwrap_or_default();
            if let Some(event) = events.into_iter().find(|e| e["source"] == "settings") {
                return event;
            }
        }
    };
    tokio::time::timeout(WAIT, event)
        .await
        .expect("a settings event")
}

#[tokio::test]
async fn an_order_changes_the_switch_once_for_every_client_and_survives_a_restart() {
    let name = "notifications_order";
    let db = alpha_db(name);
    let dir = home(name);
    let m = scripted_turns(
        [
            calls_it("unset", true),
            calls_it("off", false),
            calls_it("off_again", false),
            calls_it("on", true),
            calls_it("on_again", true),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
    let core = owned(&db, &m, &dir);
    let owner = Some(OWNER_ADDRESS);
    let mut other_client = listening(&core).await;

    say_from(&core, owner, typed("알림 켜줘")).await;
    assert_eq!(
        told(&m, "unset"),
        json!({"enabled": true, "changed": false})
    );
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));

    say_from(&core, owner, typed(OFF)).await;
    assert_eq!(told(&m, "off"), json!({"enabled": false, "changed": true}));
    let event = settings_event(&mut other_client).await;
    assert_eq!(
        (&event["kind"], &event["id"]),
        (&json!("revised"), &json!("r1"))
    );
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));
    assert_eq!(
        db_one::<Value>(&db, "SELECT by - 'ordered_at' FROM public.settings").await,
        json!({"kind": "app", "principal": "owner", "device": "alpha"})
    );
    let ordered = "SELECT (by ->> 'ordered_at')::timestamptz < at FROM public.settings";
    assert!(db_one::<bool>(&db, ordered).await);

    say_from(&core, owner, typed("알림 꺼줘.")).await;
    assert_eq!(
        told(&m, "off_again"),
        json!({"enabled": false, "changed": false})
    );
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));

    drop(other_client);
    drop(core);
    let core = owned(&db, &m, &dir);
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));

    say_from(&core, owner, typed("Please turn on all notifications")).await;
    assert_eq!(told(&m, "on"), json!({"enabled": true, "changed": true}));
    assert_eq!(switch(&db, &core).await, (json!(true), 2, 2));
    say_from(&core, owner, typed("모든 알림 켜줘")).await;
    assert_eq!(
        told(&m, "on_again"),
        json!({"enabled": true, "changed": false})
    );
    assert_eq!(switch(&db, &core).await, (json!(true), 2, 2));
}

#[tokio::test]
async fn words_that_are_not_the_owners_own_order_change_nothing() {
    let name = "notifications_refused";
    let db = alpha_db(name);
    let dir = home(name);
    let owner = Some(OWNER_ADDRESS);
    let text = json!({"type": "text", "text": OFF});
    let pasted = json!({"type": "pasted", "text": OFF});
    let forwarded = json!({"type": "forwarded", "text": OFF, "from": "Pine"});
    let refused = [
        ("no_device", None, typed(OFF)),
        ("other_device", Some(OTHER_ADDRESS), typed(OFF)),
        (
            "one_chat",
            owner,
            typed("Turn off notifications for this chat"),
        ),
        ("one_report", owner, typed("Send the 10:00 report at noon")),
        ("a_while", owner, typed("Turn off notifications until 6")),
        ("question", owner, typed("Turn off notifications?")),
        ("negation", owner, typed("알림 끄지 마")),
        ("quotation", owner, typed("\"Turn off notifications\"")),
        ("quoted_line", owner, typed("> Turn off notifications")),
        ("opposite", owner, typed("Turn notifications on")),
        ("pasted", owner, json!({"parts": [pasted]})),
        ("beside_pasted", owner, json!({"parts": [text, pasted]})),
        ("forwarded", owner, json!({"parts": [forwarded]})),
        (
            "beside_forwarded",
            owner,
            json!({"parts": [text, forwarded]}),
        ),
        ("with_image", owner, typed_with(OFF, &[url()])),
    ];
    let mut replies: Vec<Reply> = refused
        .iter()
        .flat_map(|(id, ..)| calls_it(id, false))
        .collect();
    replies.push(says("Do you want them off?"));
    for id in ["earlier_turn", "card_answer", "routine", "no_owner"] {
        replies.extend(calls_it(id, false));
    }
    replies.extend(calls_it("order", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    let unchanged = async |core: &Core, id: &str| {
        let answer = told(&m, id);
        assert!(answer["error"].is_string(), "{id}: {answer}");
        assert_eq!(switch(&db, core).await, (Value::Null, 0, 0), "{id}");
    };

    for (id, address, body) in refused {
        say_from(&core, address, body).await;
        unchanged(&core, id).await;
    }

    say_from(&core, owner, typed(OFF)).await;
    say_from(&core, owner, typed("Thanks.")).await;
    unchanged(&core, "earlier_turn").await;

    let card = open_todo(&db, "alpha", "What should change?", None, &[]).await;
    let asked = m.requests().len();
    let answered = client()
        .post(format!("{}/goals/items/{card}/answer", api(&core)))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"text": OFF}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    settled(&db, &m, asked + 3).await;
    unchanged(&core, "card_answer").await;

    let asked = m.requests().len();
    run_routine(&db, &core, OFF).await;
    settled(&db, &m, asked + 3).await;
    unchanged(&core, "routine").await;

    drop(core);
    let core = Core::launch(&db, &m, &[("LINA_HOME", dir.to_str().unwrap())], NO_OWNER);
    say_from(&core, owner, typed(OFF)).await;
    unchanged(&core, "no_owner").await;

    // The same call after the person's own order does change it, so nothing above was refused for another reason.
    drop(core);
    let core = owned(&db, &m, &dir);
    say_from(&core, owner, typed(OFF)).await;
    assert_eq!(
        told(&m, "order"),
        json!({"enabled": false, "changed": true})
    );
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));
}

#[tokio::test]
async fn the_newest_message_of_the_turn_decides() {
    let name = "notifications_steered";
    let db = alpha_db(name);
    let dir = home(name);
    let (release_first, first_gate) = std::sync::mpsc::channel();
    let (release_second, second_gate) = std::sync::mpsc::channel();
    let gated = |gate| Reply::Gated(vec!["One ".into(), "moment.".into()], gate);
    let mut replies = vec![gated(first_gate)];
    replies.extend(calls_it("newer_order", false));
    replies.push(gated(second_gate));
    replies.extend(calls_it("older_order", true));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);

    for (opening, joining, release) in [
        ("How was your day?", OFF, release_first),
        ("Turn notifications on", "What time is it?", release_second),
    ] {
        let mut turn = send_from(&core, Some(OWNER_ADDRESS), typed(opening)).await;
        let mut body = String::new();
        read(&mut turn, &mut body, Some("event: assistant.delta")).await;
        let joined = send_from(&core, Some(OWNER_ADDRESS), typed(joining)).await;
        assert_eq!(frames(&whole(joined).await)[0].data["delivery"], "steered");
        release.send(()).unwrap();
        read(&mut turn, &mut body, None).await;
        done(&frames(&body));
    }

    assert_eq!(
        told(&m, "newer_order"),
        json!({"enabled": false, "changed": true})
    );
    assert!(told(&m, "older_order")["error"].is_string());
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));
}

#[tokio::test]
async fn a_write_the_settings_refuse_is_told_as_a_failure_and_changes_nothing() {
    let name = "notifications_failed";
    let db = alpha_db(name);
    let dir = home(name);
    let m = scripted_turns(calls_it("off", false).into());
    let core = owned(&db, &m, &dir);
    // A stored value this version does not allow, so no settings write passes the check.
    db_batch(
        &db,
        r#"INSERT INTO public.settings (rev, by, base, settings) VALUES
            (1, '{"kind": "cli", "principal": "owner", "device": "desk"}', 0, '{"todos": {"ceiling": 0}}')"#,
    )
    .await;

    say_from(&core, Some(OWNER_ADDRESS), typed(OFF)).await;
    let answer = told(&m, "off");
    assert!(
        vs(&answer, "error").starts_with("Nothing was changed"),
        "{answer}"
    );
    assert!(answer.get("changed").is_none(), "{answer}");
    assert_eq!(switch(&db, &core).await, (Value::Null, 1, 0));
}

#[tokio::test]
async fn an_order_that_answers_something_changes_nothing_even_once_edited() {
    let name = "notifications_reply";
    let db = alpha_db(name);
    let dir = home(name);
    let mut replies = vec![says("Here is the 10:00 report.")];
    replies.extend(calls_it("reply", false));
    let mut releases = Vec::new();
    for id in ["edited_reply", "edited_card_reply", "edited_retry"] {
        let (release, gate) = std::sync::mpsc::channel();
        releases.push(release);
        replies.push(Reply::Gated(vec!["One ".into(), "moment.".into()], gate));
        replies.extend(calls_it(id, false));
    }
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);

    let first = uuid::Uuid::new_v4();
    let mut asked = typed("Send me the report.");
    asked["id"] = json!(first);
    say_from(&core, Some(OWNER_ADDRESS), asked).await;
    let report: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE role = 'assistant' ORDER BY message_id DESC LIMIT 1",
    )
    .await;
    let mut reply = typed(OFF);
    reply["reply_to"] = json!(report);
    say_from(&core, Some(OWNER_ADDRESS), reply).await;

    let draft = |key: &str, value: Value| {
        let mut body = typed("What is this about?");
        body[key] = value;
        body
    };
    let card = open_todo(&db, "alpha", "What should change?", None, &[]).await;
    let talk = "/agents/alpha/talk".to_owned();
    let drafts = [
        (talk.clone(), draft("reply_to", json!(report))),
        (
            format!("/goals/items/{card}/talk"),
            typed("What is this about?"),
        ),
        (talk, draft("retry_of", json!(first))),
    ];
    for ((path, draft), release) in drafts.into_iter().zip(releases) {
        edited_into_the_order(&core, OWNER_ADDRESS, &path, draft, release, async {}).await;
    }

    for id in ["reply", "edited_reply", "edited_card_reply", "edited_retry"] {
        let answer = told(&m, id);
        assert!(answer["error"].is_string(), "{id}: {answer}");
    }
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
}

#[tokio::test]
async fn an_owners_message_edited_into_an_order_on_another_device_changes_nothing() {
    let name = "notifications_edited_elsewhere";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    replies.extend(calls_it("edited_elsewhere", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);

    let draft = typed("What time is it?");
    let talk = "/agents/alpha/talk";
    edited_into_the_order(&core, OTHER_ADDRESS, talk, draft, release, async {}).await;

    let answer = told(&m, "edited_elsewhere");
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
}

#[tokio::test]
async fn an_order_does_not_undo_a_change_made_after_it() {
    let name = "notifications_overtaken";
    let db = alpha_db(name);
    let dir = home(name);
    let (release_second_call, second_call) = std::sync::mpsc::channel();
    let (release_turn, turn) = std::sync::mpsc::channel();
    let [find, call, _] = calls_it("first_call", false);
    let again = (
        "second_call".into(),
        "notifications_set".into(),
        json!({"enabled": false}),
    );
    let mut replies = vec![
        find,
        call,
        Reply::GatedCalls(vec![again], second_call),
        says("Noted."),
        Reply::Gated(vec!["One ".into(), "moment.".into()], turn),
    ];
    replies.extend(calls_it("edited_later", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    let mut changes = listening(&core).await;

    let ordered = send_from(&core, Some(OWNER_ADDRESS), typed(OFF)).await;
    settings_event(&mut changes).await;
    switch_in_app(&core, true).await;
    release_second_call.send(()).unwrap();
    done(&frames(&whole(ordered).await));
    assert_eq!(
        told(&m, "first_call"),
        json!({"enabled": false, "changed": true})
    );
    let answer = told(&m, "second_call");
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(switch(&db, &core).await, (json!(true), 2, 2));

    // Words written after the change are the newer ones, also when they are an edit of an older draft.
    let meanwhile = async {
        switch_in_app(&core, false).await;
        switch_in_app(&core, true).await;
    };
    let draft = typed("What time is it?");
    let talk = "/agents/alpha/talk";
    edited_into_the_order(&core, OWNER_ADDRESS, talk, draft, release_turn, meanwhile).await;
    assert_eq!(
        told(&m, "edited_later"),
        json!({"enabled": false, "changed": true})
    );
    assert_eq!(switch(&db, &core).await, (json!(false), 5, 5));
}

#[tokio::test]
async fn an_order_that_waits_for_a_routine_does_not_undo_a_change_made_meanwhile() {
    let name = "notifications_waiting";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    replies.extend(calls_it("late", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    run_routine(&db, &core, "Say hello.").await;
    until_requests(&m, 1).await;

    let order = send_from(&core, Some(OWNER_ADDRESS), typed(OFF)).await;
    switch_in_app(&core, false).await;
    switch_in_app(&core, true).await;
    let stored = db_cnt(&db, "talk.messages WHERE speaker = 'owner'").await;
    assert_eq!(stored, 0, "the order still waits in memory");
    release.send(()).unwrap();
    done(&frames(&whole(order).await));

    let answer = told(&m, "late");
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(switch(&db, &core).await, (json!(true), 2, 2));
}

/// Each correction arrives before the order it corrects is carried out, so it is older than that write.
#[tokio::test]
async fn the_last_of_several_waiting_orders_wins() {
    let name = "notifications_corrected";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    let orders = [
        ("first", OFF, false),
        ("corrected", "Turn notifications on", true),
        ("corrected_again", OFF, false),
    ];
    for (id, _, enabled) in orders {
        replies.extend(calls_it(id, enabled));
    }
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    let mut running = send_from(&core, Some(OWNER_ADDRESS), typed("How was your day?")).await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;

    let mut waiting = Vec::new();
    for (_, words, _) in orders {
        let mut order = send_from(&core, Some(OWNER_ADDRESS), typed_after(words)).await;
        let mut body = String::new();
        read(&mut order, &mut body, Some("event: talk.started")).await;
        waiting.push((order, body));
    }
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
    release.send(()).unwrap();
    for (mut order, mut body) in waiting {
        read(&mut order, &mut body, None).await;
        done(&frames(&body));
    }

    for (id, _, enabled) in orders {
        assert_eq!(
            told(&m, id),
            json!({"enabled": enabled, "changed": true}),
            "{id}"
        );
    }
    assert_eq!(switch(&db, &core).await, (json!(false), 3, 3));

    let contract: Value =
        serde_norway::from_str(include_str!("../../../contracts/openapi/platform.yaml")).unwrap();
    let by = jsonschema::draft7::new(&contract["components"]["schemas"]["By"]).unwrap();
    let history = get_json(&core, "/settings/history").await;
    for line in arr(&history["revisions"]) {
        by.validate(&line["by"]).unwrap();
        assert!(line["by"]["ordered_at"].is_string(), "{line}");
    }
}

/// The correction joins the running turn and finds the switch as it wants it, so it writes no revision.
#[tokio::test]
async fn a_correction_that_changes_nothing_still_outdates_a_waiting_order() {
    let name = "notifications_corrected_in_turn";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    replies.extend(calls_it("correction", true));
    replies.extend(calls_it("waiting", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    let owner = Some(OWNER_ADDRESS);
    let mut running = send_from(&core, owner, typed("How was your day?")).await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;

    let mut waiting = send_from(&core, owner, typed_after(OFF)).await;
    let mut waiting_body = String::new();
    read(&mut waiting, &mut waiting_body, Some("event: talk.started")).await;
    let joined = send_from(&core, owner, typed("Turn notifications on")).await;
    assert_eq!(frames(&whole(joined).await)[0].data["delivery"], "steered");
    release.send(()).unwrap();
    read(&mut running, &mut body, None).await;
    done(&frames(&body));
    read(&mut waiting, &mut waiting_body, None).await;
    done(&frames(&waiting_body));

    assert_eq!(
        told(&m, "correction"),
        json!({"enabled": true, "changed": false})
    );
    let answer = told(&m, "waiting");
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
}

#[tokio::test]
async fn an_order_to_another_agent_outdates_a_waiting_one_and_tells_clients_nothing() {
    let name = "notifications_two_agents";
    let db = alpha_db(name);
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    replies.extend(calls_it("correction", true));
    replies.extend(calls_it("waiting", false));
    let mut replies = replies.into_iter();
    // Beta's requests are answered while alpha's is still held.
    let m = Magpie::concurrent(move |request| {
        source_facts(request).unwrap_or_else(|| replies.next().expect("a scripted reply"))
    });
    let core = owned(&db, &m, &dir);
    let owner = Some(OWNER_ADDRESS);
    let mut client_events = listening(&core).await;
    let mut running = send_from(&core, owner, typed("How was your day?")).await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;
    let waiting = send_from(&core, owner, typed_after(OFF)).await;

    let correction = send_to(&core, "beta", owner, typed("Turn notifications on")).await;
    done(&frames(&whole(correction).await));
    assert_eq!(
        told(&m, "correction"),
        json!({"enabled": true, "changed": false})
    );
    release.send(()).unwrap();
    read(&mut running, &mut body, None).await;
    done(&frames(&body));
    done(&frames(&whole(waiting).await));

    let answer = told(&m, "waiting");
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));

    // The first settings event a client gets is the first real change.
    switch_in_app(&core, false).await;
    let event = settings_event(&mut client_events).await;
    assert_eq!(
        (&event["kind"], &event["id"]),
        (&json!("revised"), &json!("r1"))
    );
}

/// A routine's turn takes no message, so the first order waits in memory and is stored after the second.
#[tokio::test]
async fn the_newest_message_is_the_one_received_last_not_stored_last() {
    let name = "notifications_stored_late";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let mut replies = vec![Reply::Gated(vec!["One ".into(), "moment.".into()], gate)];
    replies.extend(calls_it("newest", true));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    run_routine(&db, &core, "Say hello.").await;
    until_requests(&m, 1).await;

    let owner = Some(OWNER_ADDRESS);
    let first = send_from(&core, owner, typed(OFF)).await;
    let last = send_from(&core, owner, typed_after("Turn notifications on")).await;
    release.send(()).unwrap();
    assert_eq!(frames(&whole(first).await)[0].data["delivery"], "steered");
    done(&frames(&whole(last).await));

    assert_eq!(
        told(&m, "newest"),
        json!({"enabled": true, "changed": false})
    );
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
}

#[tokio::test]
async fn a_reply_changes_nothing_when_the_message_it_answers_is_not_found() {
    let name = "notifications_lost_reply";
    let db = alpha_db(name);
    let dir = home(name);
    let mut replies = vec![says("Here is the 10:00 report.")];
    replies.extend(calls_it("unknown", false));
    replies.extend(calls_it("forgotten", false));
    let m = scripted_turns(replies);
    let core = owned(&db, &m, &dir);
    say_from(&core, Some(OWNER_ADDRESS), typed("Send me the report.")).await;
    let report: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE role = 'assistant' ORDER BY message_id DESC LIMIT 1",
    )
    .await;

    let unknown = format!("agent:alpha:{}", uuid::Uuid::new_v4().simple());
    let mut taken = Vec::new();
    for (id, target) in [("unknown", unknown), ("forgotten", report.clone())] {
        if id == "forgotten" {
            let forget = "UPDATE talk.messages SET forgotten_at = now() WHERE uid = $1";
            assert_eq!(db_exec(&db, forget, &[&report]).await, 1);
        }
        let mut reply = typed(OFF);
        reply["reply_to"] = json!(target);
        say_from(&core, Some(OWNER_ADDRESS), reply).await;
        if !told(&m, id)["error"].is_string() {
            taken.push(id);
        }
    }
    assert!(taken.is_empty(), "taken as orders: {taken:?}");
    assert_eq!(switch(&db, &core).await, (Value::Null, 0, 0));
    let history = get_json(&core, "/agents/alpha/talk").await;
    let shown = arr(&history["messages"]);
    assert!(shown.iter().any(|m| m["role"] == "user"), "{history}");
    assert!(
        shown.iter().all(|m| m.get("reply_to").is_none()),
        "{history}"
    );
}

/// `goal_open` holds the events' lock when it writes to the person's message, and the calls of one turn run at once.
#[tokio::test]
async fn an_order_and_a_goal_opened_beside_it_do_not_block_each_other() {
    let name = "notifications_beside_goal";
    let db = alpha_db(name);
    let dir = home(name);
    let (release, gate) = std::sync::mpsc::channel();
    let [find, ..] = calls_it("order", false);
    let order = (
        "order".into(),
        "notifications_set".into(),
        json!({"enabled": false}),
    );
    let m = scripted_turns(vec![
        find,
        Reply::GatedCalls(vec![order], gate),
        says("Noted."),
    ]);
    let core = owned(&db, &m, &dir);
    let turn = send_from(&core, Some(OWNER_ADDRESS), typed(OFF)).await;
    until_requests(&m, 2).await;

    let goal = owner(&db).await;
    goal.batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    release.send(()).unwrap();
    held(&goal).await;
    goal.batch_execute(
        "UPDATE talk.messages SET native = native || '{\"opened\": []}' WHERE speaker = 'owner'; COMMIT",
    )
    .await
    .expect("the order does not hold the message while it waits");

    done(&frames(&whole(turn).await));
    assert_eq!(
        told(&m, "order"),
        json!({"enabled": false, "changed": true})
    );
    assert_eq!(switch(&db, &core).await, (json!(false), 1, 1));
}
