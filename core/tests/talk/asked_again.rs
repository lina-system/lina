//! A question the person already answered in this conversation is not asked again (lina#766): the same question,
//! word for word or with only case, spacing or end punctuation changed and the same choices, gets the recorded answer
//! back and opens no card. A different question asks as before, and a judgement or a question about an act always
//! asks: an earlier answer never stands in for the gate.

use super::*;

const DAY: &str = "Which day?";

fn day(id: &str, question: &str, choices: &[&str], extra: Value) -> Reply {
    let mut args = json!({"question": question, "choices": choices, "recommend": "Friday", "reason": "The room is free on Friday."});
    if let (Some(a), Some(e)) = (args.as_object_mut(), extra.as_object()) {
        a.extend(e.clone());
        if a.contains_key("judgement") {
            a.remove("recommend");
        }
    }
    call1(id, "clarify", args)
}

async fn cards_for(db: &Database, what: &str) -> i64 {
    q1(
        db,
        "SELECT count(*) FROM goals.todos WHERE lower(what) LIKE lower($1)",
        &[&format!("%{}%", what.trim_end_matches('?'))],
    )
    .await
}

#[tokio::test]
async fn a_question_answered_in_this_conversation_gets_its_answer_back_and_a_new_one_asks() {
    let replies = rs! {
        day("call_1", DAY, &["Monday", "Friday"], json!({})), says("I asked."),
        day("call_2", DAY, &["Monday", "Friday"], json!({})), says("Monday then."),
        day("call_3", "  which DAY ", &["Friday", "Monday"], json!({})), says("Still Monday."),
        call1("call_4", "clarify", json!({"question": "Which room?", "choices": ["A", "B"], "recommend": "A", "reason": "A seats everyone."})), says("I asked about the room."),
    };
    let (db, m, core) = start_alpha("asked_again_clarify", replies);
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    ans_ok(&core, vs(&card, "id"), json!({"option": "Monday"})).await;
    settled(&db, &m, 4).await;
    let again = result(&m, "call_2");
    assert!(
        again.contains("Monday") && !again.contains("\"asked\""),
        "{again}"
    );
    ev_end(
        &say(&core, "Check the day once more.").await,
        "run.completed done",
    );
    let reworded = result(&m, "call_3");
    assert!(
        reworded.contains("Monday") && !reworded.contains("\"asked\""),
        "{reworded}"
    );
    assert_eq!(
        cards_for(&db, DAY).await,
        1,
        "a question already answered opened a card"
    );
    ev_end(&say(&core, "And the room?").await, "run.completed done");
    assert!(result(&m, "call_4").contains("\"asked\""));
    assert_eq!(cards_for(&db, "Which room?").await, 1);
}

#[tokio::test]
async fn a_judgement_or_a_question_about_an_act_is_asked_again_whatever_was_answered() {
    let act = json!({"act": {"command": "rm -rf old-builds"}, "yes": "Monday"});
    let judged = json!({"judgement": true, "reason": "The booking commits the team; changing it later loses the slot."});
    // The first question is answered; the same one asked again as a judgement, or about an act, asks again.
    for (name, first, again) in [
        ("asked_again_judgement", judged.clone(), judged),
        ("asked_again_act", json!({}), act),
    ] {
        let replies = rs! {
            day("call_1", DAY, &["Monday", "Friday"], first), says("I asked."),
            day("call_2", DAY, &["Monday", "Friday"], again), says("I asked again."),
        };
        let (db, m, core) = start_alpha(name, replies);
        ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
        let card = on_person(&core).await.remove(0);
        ans_ok(&core, vs(&card, "id"), json!({"option": "Monday"})).await;
        settled(&db, &m, 4).await;
        assert!(
            result(&m, "call_2").contains("\"asked\""),
            "{name}: an earlier answer stood in for the gate"
        );
        assert_eq!(cards_for(&db, DAY).await, 2, "{name}");
    }
}

#[tokio::test]
async fn a_decision_the_person_answered_is_not_opened_again_by_todo_open() {
    let paint = json!({"what": "Pick the paint", "why": "The wall waits on it.", "options": ["White", "Grey"], "recommend": "White"});
    // The same words and options marked as another decision (`different`) are asked.
    let mut other = paint.clone();
    other["different"] = json!(true);
    other["material"] = json!("The back wall.");
    let replies = rs! {
        call1("call_1", "todo_open", paint.clone()), says("Asked."),
        call1("call_2", "todo_open", paint.clone()), says("Grey then."),
        call1("call_3", "todo_open", other), says("Asked about the other wall."),
    };
    let (db, m, core) = start_alpha("asked_again_todo", replies);
    ev_end(&say(&core, "Paint the wall.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    ans_ok(&core, vs(&card, "id"), json!({"option": "Grey"})).await;
    settled(&db, &m, 4).await;
    let again = result(&m, "call_2");
    assert!(again.contains("\"answered\":\"Grey\""), "{again}");
    assert_eq!(
        cards_for(&db, "Pick the paint").await,
        1,
        "an answered decision was opened again"
    );
    ev_end(
        &say(&core, "And the back wall.").await,
        "run.completed done",
    );
    let another = result(&m, "call_3");
    assert!(!another.contains("answered"), "{another}");
    assert_eq!(cards_for(&db, "Pick the paint").await, 2);
}

/// A conversation of the agent other than its chat.
async fn other_conversation(db: &Database) -> String {
    let sql = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.') RETURNING conversation_id::text";
    q1(db, sql, &[]).await
}

#[tokio::test]
async fn an_answer_by_default_is_asked_again_and_the_persons_answer_is_given_back() {
    let replies = rs! {
        day("call_1", DAY, &["Monday", "Friday"], json!({})), says("I asked."),
        says("Lunch is ordered."),
        day("call_2", DAY, &["Monday", "Friday"], json!({})), says("I asked again."),
        day("call_3", DAY, &["Monday", "Friday"], json!({})), says("Monday then."),
        day("call_4", DAY, &["Monday", "Friday", "Sunday"], json!({})), says("I asked about Sunday."),
    };
    let (db, m, core) = start_alpha("asked_again_default", replies);
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    // The next message lets the question go ahead on Friday: that is not the person's answer.
    ev_end(&say(&core, "Also order lunch.").await, "run.completed done");
    ev_end(&say(&core, "Check the day.").await, "run.completed done");
    assert!(
        result(&m, "call_2").contains("\"asked\""),
        "an answer by default was taken"
    );
    // The person answers the card asked again (a correction on the defaulted card counts the same way: todo_suite);
    // the same question then gets their answer.
    let card = on_person(&core)
        .await
        .into_iter()
        .find(|c| vs(c, "title") == DAY)
        .unwrap();
    ans_ok(&core, vs(&card, "id"), json!({"option": "Monday"})).await;
    settled(&db, &m, 7).await;
    let again = result(&m, "call_3");
    assert!(again.contains("\"answered\":\"Monday\""), "{again}");
    assert_eq!(cards_for(&db, DAY).await, 2);
    // Other choices are another question.
    ev_end(&say(&core, "Or Sunday?").await, "run.completed done");
    assert!(
        result(&m, "call_4").contains("\"asked\""),
        "an answer to other choices was taken: {}",
        result(&m, "call_4")
    );
    assert_eq!(cards_for(&db, DAY).await, 3);
}

#[tokio::test]
async fn an_answer_given_in_another_conversation_is_not_taken() {
    let paint = json!({"what": "Pick the paint", "why": "The wall waits on it.", "options": ["White", "Grey"], "recommend": "White"});
    // Answering a card starts a turn of its own: "Monday then." and "Grey then." are those turns.
    let replies = rs! {
        day("call_1", DAY, &["Monday", "Friday"], json!({})), says("I asked."), says("Monday then."),
        call1("call_2", "todo_open", paint.clone()), says("Asked."), says("Grey then."),
        day("call_3", DAY, &["Monday", "Friday"], json!({})),
        call1("call_4", "todo_open", paint), says("Asked both again."),
    };
    let (db, m, core) = start_alpha("asked_again_elsewhere", replies);
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    ans_ok(&core, vs(&card, "id"), json!({"option": "Monday"})).await;
    settled(&db, &m, 3).await;
    ev_end(&say(&core, "Paint the wall.").await, "run.completed done");
    let card = on_person(&core)
        .await
        .into_iter()
        .find(|c| vs(c, "title") == "Pick the paint")
        .unwrap();
    ans_ok(&core, vs(&card, "id"), json!({"option": "Grey"})).await;
    settled(&db, &m, 6).await;
    // Both answers move to another conversation of the same agent: the question's key, and the to-do's conversation.
    let (here, there) = (
        vs(&hist(&core).await, "session_id").to_owned(),
        other_conversation(&db).await,
    );
    let moved: i64 = q1(
        &db,
        "WITH c AS (UPDATE goals.todos SET once_key = replace(once_key, $1, $2) WHERE what = 'Which day?' RETURNING 1),
              t AS (UPDATE goals.todos SET asked_in = $2::uuid WHERE what = 'Pick the paint' RETURNING 1)
         SELECT (SELECT count(*) FROM c) + (SELECT count(*) FROM t)",
        &[&here, &there],
    )
    .await;
    assert_eq!(moved, 2);
    ev_end(
        &say(&core, "Check the day and the paint.").await,
        "run.completed done",
    );
    settled(&db, &m, 9).await;
    assert!(
        result(&m, "call_3").contains("\"asked\""),
        "a clarify answer crossed conversations"
    );
    assert!(
        !result(&m, "call_4").contains("answered"),
        "a to-do answer crossed conversations"
    );
    assert_eq!(
        (
            cards_for(&db, DAY).await,
            cards_for(&db, "Pick the paint").await
        ),
        (2, 2)
    );
}
