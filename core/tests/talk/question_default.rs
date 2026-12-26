//! A question nobody answers goes ahead on its recommendation (lina#112): the person's next message answers a card
//! only in an explicit form, any other message lets it go ahead and says so, the card stays answerable, and a chat
//! shows one question card at a time.

use super::*;
use crate::server::{OWNER_ADDRESS, owner_args};
use lina_core::goals;

const DAY: &str = "Which day?";

fn asks_day(id: &str) -> Reply {
    call1(
        id,
        "clarify",
        json!({"question": DAY, "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "The room is free on Friday."}),
    )
}

async fn todo_row(
    db: &Database,
    what: &str,
) -> (String, Option<String>, Option<String>, Option<String>) {
    let r = qrow(
        db,
        "SELECT state, answer, ended_by, note FROM goals.todos WHERE what = $1",
        &[&what],
    )
    .await;
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

fn cards(h: &Value) -> Vec<String> {
    arr(&h["messages"])
        .iter()
        .filter(|m| m["ref"]["kind"] == "item")
        .map(|m| vs(&m["ref"], "id").to_owned())
        .collect()
}

#[tokio::test]
async fn an_unsupported_recommendation_creates_no_question_or_wait() {
    for (name, choices, reason) in [
        ("choice_missing", true, None),
        ("choice_empty", true, Some("")),
        ("choice_blank", true, Some(" \t\n")),
        ("free_missing", false, None),
        ("free_empty", false, Some("")),
        ("free_blank", false, Some(" \t\n")),
    ] {
        let mut args = json!({"question": DAY, "recommend": "Friday"});
        if choices {
            args["choices"] = json!(["Monday", "Friday"]);
        }
        if let Some(reason) = reason {
            args["reason"] = json!(reason);
        }
        let (db, m, core) = start_alpha(
            name,
            rs! { call1("call_day", "clarify", args), says("I will check.") },
        );
        say_ok(&core, "Book the meeting.").await;
        let out = result(&m, "call_day");
        let count = q1::<i64>(&db, "SELECT count(*) FROM goals.todos", &[]).await;
        assert_eq!(count, 0, "{name}: {out}");
        let error = serde_json::from_str::<Value>(&out).unwrap();
        assert!(vs(&error, "error").contains("reason"), "{name}: {out}");
    }
}

#[tokio::test]
async fn a_message_that_does_not_answer_the_card_lets_it_go_ahead_and_a_later_answer_corrects_it() {
    let replies = rs! { asks_day("call_ask"), says("I asked."), says("Lunch is ordered."), says("Monday then.") };
    let (db, m, core) = start_alpha("question_default_next", replies);
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    ev_end(&say(&core, "Also order lunch.").await, "run.completed done");
    assert_eq!(
        todo_row(&db, DAY).await,
        (
            "done".into(),
            Some("Friday".into()),
            Some("core".into()),
            None
        )
    );
    let told = until_requests(&m, 3).await[2].body.to_string();
    assert!(
        told.contains("Also order lunch.")
            && told.contains("went ahead on your recommendation: Friday"),
        "{told}"
    );

    // The card stays answerable: another option is the person's answer, a correction of the default.
    ans_ok(&core, vs(&card, "id"), json!({"option": "Monday"})).await;
    let sent = until_requests(&m, 4).await;
    assert!(last_said(&sent[3]).contains("My answer to \"Which day?\": Monday"));
    assert_eq!(
        todo_row(&db, DAY).await,
        (
            "done".into(),
            Some("Monday".into()),
            Some("person".into()),
            Some("corrects the default: Friday".into())
        )
    );
}

#[tokio::test]
async fn a_reply_to_the_card_or_its_option_by_label_or_number_answers_it() {
    for (db, words, by_item, answer) in [
        ("question_default_label", "Monday", false, "Monday"),
        ("question_default_number", "2", false, "Monday"),
        (
            "question_default_reply",
            "the one after the holiday",
            true,
            "the one after the holiday",
        ),
    ] {
        let (db, _m, core) = start_alpha(
            db,
            rs! { asks_day("call_ask"), says("I asked."), says("Noted.") },
        );
        ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
        let card = on_person(&core).await.remove(0);
        let sent = if by_item {
            reply_to(&core, vs(&card, "id"), words).await
        } else {
            say(&core, words).await
        };
        ev_end(&sent, "run.completed done");
        let row = todo_row(&db, DAY).await;
        assert_eq!(
            (row.1.as_deref(), row.2.as_deref()),
            (Some(answer), Some("person")),
            "{words}"
        );
    }
}

#[tokio::test]
async fn numbered_replies_record_the_displayed_button_value() {
    for (name, number, targeted, answer) in [
        ("day_chat_one", "1", false, "Friday"),
        ("day_chat_two", "2", false, "Monday"),
        ("day_chat_three", "3", false, "Sunday"),
        ("day_reply_one", "1", true, "Friday"),
        ("day_reply_two", "2", true, "Monday"),
        ("day_reply_three", "3", true, "Sunday"),
        ("day_judgement", "1", false, "Monday"),
    ] {
        let mut args = json!({"question": DAY, "choices": ["Monday", "Friday", "Sunday"]});
        if name == "day_judgement" {
            args["judgement"] = json!(true);
            args["reason"] =
                json!("The room is nonrefundable; if the date slips, the booking is lost.");
        } else {
            args["recommend"] = json!("Friday");
            args["reason"] = json!("Everyone is free on Friday.");
        }
        let (db, _m, core) = start_alpha(
            name,
            rs! { call1("call_day", "clarify", args), says("I asked."), says("Noted.") },
        );
        ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
        let card = on_person(&core).await.remove(0);
        let sent = if targeted {
            reply_to(&core, vs(&card, "id"), number).await
        } else {
            say(&core, number).await
        };
        ev_end(&sent, "run.completed done");
        let row = todo_row(&db, DAY).await;
        assert_eq!(
            (row.1.as_deref(), row.2.as_deref()),
            (Some(answer), Some("person")),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_chat_shows_one_question_card_at_a_time() {
    let second = call1(
        "call_ask_2",
        "clarify",
        json!({"question": "Which room?", "choices": ["A", "B"], "recommend": "A", "reason": "A seats everyone."}),
    );
    let (db, m, core) = start_alpha(
        "question_default_one_card",
        rs! { asks_day("call_ask"), second, says("I asked."), says("Noted."), says("Room B.") },
    );
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let first = cards(&hist(&core).await);
    assert_eq!(first.len(), 1, "two question cards are shown at once");
    let waits = "SELECT what, auto_at IS NOT NULL, shown_at IS NOT NULL FROM goals.todos ORDER BY created_at";
    let rows: Vec<(String, bool, bool)> = qrows(&db, waits, &[])
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        rows,
        [
            (DAY.into(), true, true),
            ("Which room?".into(), false, false)
        ]
    );

    ans_ok(&core, &first[0], json!({"option": "Monday"})).await;
    settled(&db, &m, 4).await;
    let shown = cards(&hist(&core).await);
    assert_eq!(
        shown.len(),
        2,
        "the held question was not shown when the first ended"
    );
    let room: (bool, bool) = {
        let r = qrow(&db, "SELECT auto_at IS NOT NULL, shown_at IS NOT NULL FROM goals.todos WHERE what = 'Which room?'", &[]).await;
        (r.get(0), r.get(1))
    };
    assert_eq!(room, (true, true), "its wait starts when it is shown");

    let before = turns(&db).await;
    assert_eq!(before, ["complete", "complete"]);
    let path = format!("/goals/items/{}/talk", first[0]);
    let (status, result) = post_json(&core, &path, &typed("2")).await;
    assert_eq!(status, 409);
    assert_eq!(result["error"]["code"], "not_open");
    assert_eq!(turns(&db).await, before);
    assert_eq!(todo_row(&db, DAY).await.1.as_deref(), Some("Monday"));
    assert_eq!(todo_row(&db, "Which room?").await.0, "open");
    assert_eq!(on_person(&core).await[0]["id"], shown[1]);
    ev_end(&say(&core, "2").await, "run.completed done");
    assert_eq!(turns(&db).await, ["complete", "complete", "complete"]);
    assert_eq!(todo_row(&db, "Which room?").await.1.as_deref(), Some("B"));
}

#[tokio::test]
async fn a_to_do_with_no_options_and_a_judgement_take_no_recommendation_and_never_go_ahead() {
    let drive = json!({"what": "Plug in the backup drive", "why": "The copy needs it."});
    let pay = json!({"question": "Pay the deposit?", "choices": ["Pay it", "Wait"], "judgement": true, "reason": "The deposit is nonrefundable."});
    let mut chosen = pay.clone();
    chosen["recommend"] = json!("Wait");
    let (db, m, core) = start_alpha(
        "question_default_action",
        rs! { call1("call_todo", "todo_open", drive), says("Asked."), call1("call_chosen", "clarify", chosen), call1("call_pay", "clarify", pay), says("I asked."), says("Sunny.") },
    );
    ev_end(
        &say(&core, "Back up the photos.").await,
        "run.completed done",
    );
    assert!(
        !result(&m, "call_todo").contains("error"),
        "{}",
        result(&m, "call_todo")
    );
    ev_end(&say(&core, "And the deposit?").await, "run.completed done");
    let wait = |what: &'static str| {
        let db = &db;
        async move {
            q1::<bool>(
                db,
                "SELECT auto_at IS NOT NULL FROM goals.todos WHERE what = $1",
                &[&what],
            )
            .await
        }
    };
    assert!(
        !wait("Plug in the backup drive").await,
        "a to-do with no options took a wait"
    );
    assert!(result(&m, "call_chosen").contains("a judgement takes no recommend"));
    assert!(!wait("Pay the deposit?").await, "a judgement took a wait");
    ev_end(
        &say(&core, "How is the weather?").await,
        "run.completed done",
    );
    assert_eq!(todo_row(&db, "Pay the deposit?").await.0, "open");
}

#[tokio::test]
async fn a_to_do_asked_again_with_options_goes_ahead_like_a_new_one() {
    let plain = json!({"what": "Pick the paint", "why": "The wall waits on it."});
    let choice = json!({"what": "Pick the paint", "why": "The wall waits on it.", "options": ["White", "Grey"], "recommend": "White"});
    let (db, m, core) = start_alpha(
        "question_default_again",
        rs! { call1("call_plain", "todo_open", plain), says("Asked."), call1("call_choice", "todo_open", choice), says("Asked again.") },
    );
    ev_end(&say(&core, "Paint the wall.").await, "run.completed done");
    ev_end(&say(&core, "Which paint then?").await, "run.completed done");
    assert!(
        !result(&m, "call_choice").contains("error"),
        "{}",
        result(&m, "call_choice")
    );
    let rows: Vec<bool> = qrows(
        &db,
        "SELECT auto_at IS NOT NULL FROM goals.todos WHERE what = 'Pick the paint'",
        &[],
    )
    .await
    .iter()
    .map(|r| r.get(0))
    .collect();
    assert_eq!(
        rows,
        [true],
        "the to-do asked again with options took no wait"
    );
}

#[tokio::test]
async fn two_questions_asked_in_one_reply_show_one_card() {
    let day = r#"{"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "Everyone is free on Monday."}"#;
    let room = r#"{"question": "Which room?", "choices": ["A", "B"], "recommend": "A", "reason": "A seats everyone."}"#;
    let both = Reply::Said(
        vec![],
        vec![
            raw_call("call_day", "clarify", day),
            raw_call("call_room", "clarify", room),
        ],
    );
    let (db, _m, core) = start_alpha(
        "question_default_same_reply",
        rs! { both, says("I asked.") },
    );
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let shown: i64 = q1(
        &db,
        "SELECT count(*) FROM goals.todos WHERE shown_at IS NOT NULL",
        &[],
    )
    .await;
    assert_eq!(shown, 1, "two question cards are shown at once");
}

/// A core that knows the owner's device, on the store of an earlier one when there was one.
fn gated(name: &str, db: &Database, replies: Vec<Reply>) -> (Magpie, Core) {
    let owned = owner_args(&scratch(&format!("{name}-owner")));
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let m = scripted_turns(replies);
    let core = Core::start_with_args(db, &m, &args);
    (m, core)
}

async fn hold(core: &Core, item: &str, hold: bool) -> Value {
    let url = core.agents.strip_suffix("/agents").unwrap();
    let r = client()
        .post(format!("{url}/goals/items/{item}/hold"))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"hold": hold}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    r.json().await.unwrap()
}

/// One pass of the core's clock a day from now, long after every wait.
async fn a_day_later(db: &Database) -> usize {
    let at = std::time::SystemTime::now() + Duration::from_secs(86_400);
    goals::go_ahead(&store(db).await, chrono::DateTime::from(at))
        .await
        .len()
}

#[tokio::test]
async fn a_question_on_hold_outlasts_the_next_message_the_wait_and_a_restart_until_its_answer() {
    let name = "question_hold";
    let db = alpha_db(name);
    let (m, core) = gated(
        name,
        &db,
        rs! { asks_day("call_ask"), says("I asked."), says("Lunch is ordered.") },
    );
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    assert!(card["todo"].get("on_hold").is_none(), "{card}");
    let held = hold(&core, id, true).await;
    assert_eq!(
        (&held["todo"]["on_hold"], &held["on_person"]),
        (&json!(true), &json!(true)),
        "{held}"
    );
    let open = ("open".to_owned(), None, None, None);

    ev_end(&say(&core, "Also order lunch.").await, "run.completed done");
    assert_eq!(todo_row(&db, DAY).await, open, "the next message ended it");
    let told = until_requests(&m, 3).await[2].body.to_string();
    assert!(
        !told.contains("went ahead on your recommendation")
            && told.contains("On hold by the person"),
        "{told}"
    );
    assert_eq!(a_day_later(&db).await, 0);
    assert_eq!(todo_row(&db, DAY).await, open, "the wait ended it");

    drop(core);
    let (m, core) = gated(name, &db, rs! { says("Two chairs."), says("Monday then.") });
    // "2" answers the agent's last words here, not a card set aside before the restart.
    ev_end(&say(&core, "2").await, "run.completed done");
    assert_eq!(a_day_later(&db).await, 0);
    assert_eq!(todo_row(&db, DAY).await, open, "the restart ended it");

    ans_ok(&core, id, json!({"option": "Monday"})).await;
    let sent = until_requests(&m, 2).await;
    assert!(last_said(&sent[1]).contains("My answer to \"Which day?\": Monday"));
    let answered = (
        "done".to_owned(),
        Some("Monday".to_owned()),
        Some("person".to_owned()),
        None,
    );
    assert_eq!(todo_row(&db, DAY).await, answered);
    let read = item_json(&core, id).await;
    assert!(read["todo"].get("on_hold").is_none(), "{read}");
}

#[tokio::test]
async fn a_question_on_hold_lets_the_next_one_be_asked_and_waits_again_once_lifted() {
    let name = "question_hold_lifted";
    let db = alpha_db(name);
    let room = call1(
        "call_room",
        "clarify",
        json!({"question": "Which room?", "choices": ["A", "B"], "recommend": "A", "reason": "A seats everyone."}),
    );
    let (_m, core) = gated(
        name,
        &db,
        rs! { asks_day("call_ask"), room, says("I asked."), says("Room A."), says("Friday then.") },
    );
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let day = cards(&hist(&core).await).remove(0);
    hold(&core, &day, true).await;
    let shown = cards(&hist(&core).await).len();
    assert_eq!(shown, 2, "the hold kept the next question back");
    ev_end(&say(&core, "Also order lunch.").await, "run.completed done");
    assert_eq!(
        todo_row(&db, "Which room?").await.1.as_deref(),
        Some("A"),
        "a question without a hold goes ahead as before"
    );
    assert_eq!(todo_row(&db, DAY).await.0, "open");

    let lifted = hold(&core, &day, false).await;
    assert!(lifted["todo"].get("on_hold").is_none(), "{lifted}");
    let waits = "SELECT auto_at > now() FROM goals.todos WHERE what = $1";
    assert!(q1::<bool>(&db, waits, &[&DAY]).await);
    ev_end(&say(&core, "And coffee.").await, "run.completed done");
    let row = todo_row(&db, DAY).await;
    assert_eq!(
        (row.1.as_deref(), row.2.as_deref()),
        (Some("Friday"), Some("core"))
    );
}

#[tokio::test]
async fn a_message_that_only_says_to_decide_later_holds_the_question_and_a_near_miss_does_not() {
    let words = |answer: &str, by: &str| {
        (
            "done".to_owned(),
            Some(answer.to_owned()),
            Some(by.to_owned()),
            None,
        )
    };
    let held = || ("open".to_owned(), None, None, None);
    let unsure = "I'll decide later, probably Monday";
    for (name, message, by_item, row) in [
        ("hold_said_en", "I'll decide later.", false, held()),
        ("hold_said_ko", "나중에 정할게요", false, held()),
        ("hold_said_reply", "나중에 정할게", true, held()),
        (
            "hold_near_longer",
            "I'll decide later whether to come, order lunch.",
            false,
            words("Friday", "core"),
        ),
        ("hold_near_bare", "Hold on", false, words("Friday", "core")),
        ("hold_near_reply", unsure, true, words(unsure, "person")),
    ] {
        let (db, _m, core) = start_alpha(
            name,
            rs! { asks_day("call_ask"), says("I asked."), says("Noted."), says("Lunch is ordered.") },
        );
        ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
        let card = on_person(&core).await.remove(0);
        let id = vs(&card, "id");
        let sent = if by_item {
            reply_to(&core, id, message).await
        } else {
            say(&core, message).await
        };
        ev_end(&sent, "run.completed done");
        assert_eq!(todo_row(&db, DAY).await, row, "{message}");
        let on_hold = item_json(&core, id).await["todo"]["on_hold"] == true;
        assert_eq!(on_hold, row.0 == "open", "{message}");
        if on_hold {
            ev_end(&say(&core, "Also order lunch.").await, "run.completed done");
            assert_eq!(a_day_later(&db).await, 0, "{message}");
            assert_eq!(todo_row(&db, DAY).await, row, "{message}");
        }
    }
}

#[tokio::test]
async fn deciding_later_with_two_cards_open_holds_neither() {
    let name = "hold_said_two_open";
    let db = alpha_db(name);
    let room = call1(
        "call_room",
        "clarify",
        json!({"question": "Which room?", "choices": ["A", "B"], "recommend": "A", "reason": "A seats everyone."}),
    );
    let (_m, core) = gated(
        name,
        &db,
        rs! { asks_day("call_ask"), room, says("I asked."), says("Noted.") },
    );
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    // A hold set and lifted again leaves both cards shown and waiting.
    let day = cards(&hist(&core).await).remove(0);
    hold(&core, &day, true).await;
    hold(&core, &day, false).await;
    ev_end(&say(&core, "I'll decide later").await, "run.completed done");
    for (what, recommended) in [(DAY, "Friday"), ("Which room?", "A")] {
        let row = todo_row(&db, what).await;
        assert_eq!(
            (row.1.as_deref(), row.2.as_deref()),
            (Some(recommended), Some("core")),
            "{what}"
        );
    }
}

#[tokio::test]
async fn deciding_later_beside_an_open_approval_card_is_no_hold() {
    let run = json!({"command": "chmod 777 no-such-file"});
    let (db, _m, core) = start_alpha(
        "hold_said_beside_approval",
        rs! { asks_day("call_ask"), call1("call_run", "bash", run), says("I asked."), says("Noted.") },
    );
    ev_end(
        &say(&core, "Book the meeting and open the folder.").await,
        "run.completed done",
    );
    let open = on_person(&core).await;
    assert_eq!(open.len(), 2, "{open:?}");
    ev_end(&say(&core, "I'll decide later").await, "run.completed done");
    let row = todo_row(&db, DAY).await;
    assert_eq!(
        (row.1.as_deref(), row.2.as_deref()),
        (Some("Friday"), Some("core"))
    );
    let left = on_person(&core).await;
    assert!(
        left.len() == 1 && left[0]["title"] == "world/other-writable permissions",
        "{left:?}"
    );
}

#[tokio::test]
async fn deciding_later_about_a_forwarded_text_or_another_message_is_no_hold() {
    for name in [
        "hold_said_forward",
        "hold_said_to_other",
        "hold_said_to_missing",
    ] {
        let (db, _m, core) = start_alpha(
            name,
            rs! { asks_day("call_ask"), says("I asked."), says("Noted.") },
        );
        ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
        let mut body = typed("I'll decide later");
        if name == "hold_said_forward" {
            let note = json!({"type": "forwarded", "text": "Dinner on Sunday?", "from": "Ann Lee", "date": "2026-03-04T05:06:07Z"});
            body["parts"].as_array_mut().unwrap().push(note);
        } else if name == "hold_said_to_missing" {
            // The core finds no such message, so it stores no reply, and the words may still be about that one.
            body["reply_to"] = json!("agent:alpha:00000000000000000000000000000000");
        } else {
            let history = hist(&core).await;
            let earlier = arr(&history["messages"])
                .iter()
                .find(|m| m["role"] == "assistant" && vs(m, "content").starts_with("I asked"))
                .unwrap_or_else(|| panic!("{history}"));
            body["reply_to"] = earlier["id"].clone();
        }
        done(&frames(&whole(talk(&core, "alpha", body).await).await));
        let row = todo_row(&db, DAY).await;
        assert_eq!(
            (row.1.as_deref(), row.2.as_deref()),
            (Some("Friday"), Some("core")),
            "{name}"
        );
    }
}
