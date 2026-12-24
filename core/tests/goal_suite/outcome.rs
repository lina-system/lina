//! A closed goal hands its result to the owner once, with its finish, and opens no to-do for them (#55). A correction
//! the owner writes on that result opens one goal that follows it (#54). The source of a correction is the owner's
//! message, so a retry of one message opens one goal and two messages on the same goal open two. The correction is kept
//! as feedback on the decisions the finish lists (#1684).

use crate::common::*;
use lina_core::goals::{Content, Decision, Marked, Origin, Undone};

const LINE: &str = "The work stands.";
const FINISH: &str = "Finish report: The work stands.";
const FIRST: &str = "6a1f3c52-0d4e-4b8a-9c21-7e5d4c3b2a10";
const SECOND: &str = "9b2e4d63-1e5f-4c9b-8d32-8f6e5d4c3b21";
/// Client ids for messages after the first two, one per message.
const MORE: [&str; 20] = [
    "0c3f5e74-2f6a-4dac-9e43-9a7f6e5d4c32",
    "1d4a6f85-3a7b-4ebd-af54-ab8a7f6e5d43",
    "2e5b7a96-4b8c-4fce-b065-bc9b8a7f6e54",
    "3f6c8ba7-5c9d-4adf-8176-cdac9b8a7f65",
    "4a7d9cb8-6dae-4bf0-9287-debdac9b8a76",
    "5b8eadc9-7ebf-4c01-a398-efcebdac9b87",
    "6c9fbeda-8fc0-4d12-b4a9-f0dfcebdac98",
    "7da0cfeb-90d1-4e23-85ba-01e0dfcebda9",
    "8eb1d0fc-a1e2-4f34-96cb-12f1e0dfcebe",
    "9fc2e10d-b2f3-4a45-87dc-23a2f1e0dfcf",
    "a0d3f21e-c3a4-4b56-98ed-34b3a2f1e0da",
    "b1e4a32f-d4b5-4c67-89fe-45c4b3a2f1eb",
    "c2f5b430-e5c6-4d78-9a0f-56d5c4b3a2fc",
    "d3a6c541-f6d7-4e89-8b10-67e6d5c4b3ad",
    "e4b7d652-a7e8-4f9a-9c21-78f7e6d5c4be",
    "f5c8e763-b8f9-4a0b-8d32-89a8f7e6d5cf",
    "06d9f874-c9a0-4b1c-9e43-9ab9a8f7e6d0",
    "17eaa985-dab1-4c2d-8f54-abcab9a8f7e1",
    "28fbba96-ebc2-4d3e-9065-bcdbcab9a8f2",
    "390ccba7-fcd3-4e4f-a176-cdecdbcab9a3",
];
const GREEN: &str = "The shed should be green.";
const WHEN: &str = "2026-12-01T09:00:00Z";
const DECIDED: [(&str, Origin); 3] = [
    ("Blue covers best.", Origin::Agent),
    ("The ladder stays outside.", Origin::Default),
    ("Paint it on Sunday.", Origin::Person),
];
/// A 1x1 PNG the engine decodes: a picture it cannot decode is left out of the request.
const PICTURE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// A goal its agent ends after its check, holding the kind of decision that opened an owner to-do at the end before
/// #615. Its one task's run was accepted by the agent, not proven by the core.
async fn closed_by_check(name: &str) -> (Database, Store, Magpie, Core, GoalId) {
    let (db, s) = store(name).await;
    let (goal, _) = reviewed_goal(&s, "Paint the shed").await;
    let dec = Decision {
        content: Content::Sentence("The shed is blue."),
        origin: Origin::Agent,
        tier: Some(3),
        todo: None,
        message: None,
        why: None,
        turn: None,
    };
    shared(&s, async |tx| goals::decision_add(tx, goal, dec).await).await;
    let m = keyed(vec![
        ("goal", done(LINE)),
        ("goal", text(FINISH)),
        ("app", text("It is done.")),
    ]);
    let core = driver(&db, &m);
    wait_app_complete(&s).await;
    assert_eq!(goal_state(&s, goal).await, "done");
    (db, s, m, core, goal)
}

/// A goal already done and its end told to the owner, so a correction answers a delivered result.
async fn closed(name: &str) -> (Database, Store, Magpie, Core, GoalId) {
    closed_deciding(name, &[]).await
}

async fn closed_deciding(
    name: &str,
    decided: &[(&str, Origin)],
) -> (Database, Store, Magpie, Core, GoalId) {
    let (db, s) = store(name).await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    for (sentence, origin) in decided {
        decide(&s, goal, sentence, *origin).await;
    }
    let ended = shared(&s, async |tx| {
        goals::goal_done(tx, goal, Some(LINE), &[], &[]).await
    })
    .await;
    assert!(ended);
    let m = noting();
    let core = driver(&db, &m);
    until("the end was not told", async || {
        ended_notices(&s, goal).await == 1
    })
    .await;
    (db, s, m, core, goal)
}

/// A model that answers each session with a word and does nothing.
fn noting() -> Magpie {
    let replies = (0..24).flat_map(|_| [("app", text("Noted.")), ("goal", text("Noted."))]);
    keyed(replies.collect())
}

async fn decide(s: &Store, goal: GoalId, sentence: &str, origin: Origin) {
    let dec = Decision {
        content: Content::Sentence(sentence),
        origin,
        tier: None,
        todo: None,
        message: None,
        why: None,
        turn: None,
    };
    shared(s, async |tx| goals::decision_add(tx, goal, dec).await).await;
}

/// The feedback kept on the goal's decisions, oldest first.
async fn feedback(s: &Store, goal: GoalId) -> Vec<Value> {
    let sql = "SELECT to_jsonb(f) FROM goals.decision_feedback f WHERE goal_id = $1 ORDER BY at, decision_id";
    col1(s, sql, &[&goal.0]).await
}

async fn ended_notices(s: &Store, goal: GoalId) -> i64 {
    let sql = "SELECT count(*) FROM talk.messages WHERE native #>> '{ended,goal}' = $1";
    sq1(s, "alpha", sql, &[&goal.0.to_string()]).await
}

/// The owner writes `words` on the closed goal's item, with `id` the client made for the message.
async fn correct(core: &Core, goal: GoalId, id: &str, words: &str) {
    send(core, goal, id, json!([{"type": "text", "text": words}])).await;
}

/// The same as a new message that the client links to the message `earlier`, which it retries.
async fn retry(core: &Core, goal: GoalId, id: &str, earlier: &str, words: &str) {
    let parts = json!([{"type": "text", "text": words}]);
    let body = json!({"parts": parts, "id": id, "retry_of": earlier});
    post(core, goal, body).await;
}

async fn send(core: &Core, goal: GoalId, id: &str, parts: Value) {
    post(core, goal, json!({"parts": parts, "id": id})).await;
}

async fn post(core: &Core, goal: GoalId, body: Value) {
    let r = http()
        .post(format!("{}/goals/items/{}/talk", api(core), goal.0))
        .header("x-lina-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    r.text().await.unwrap();
}

async fn settle(s: &Store, goal: GoalId) {
    let sql = "SELECT conversation_id FROM goals.goals WHERE goal_id = $1";
    wait_settled(s, q1(s, sql, &[&goal.0]).await).await;
}

/// The goals that follow `goal`, oldest first, as its item shows them.
async fn followed_by(core: &Core, goal: GoalId) -> Vec<Value> {
    let it = item(core, goal.0).await;
    let Some(after) = it["goal"]["followed_by"].as_array() else {
        panic!("the closed goal's item names no goal.followed_by: {it}");
    };
    after.clone()
}

async fn next_goal(core: &Core, goal: &Value) -> Value {
    item(core, Uuid::parse_str(goal.as_str().unwrap()).unwrap()).await["goal"].clone()
}

async fn goal_count(s: &Store) -> i64 {
    q1(s, "SELECT count(*) FROM goals.goals", &[]).await
}

#[tokio::test]
async fn a_goal_closed_by_its_check_opens_no_to_do_for_the_owner() {
    let (_db, s, _m, _core, goal) = closed_by_check("outcome_no_todo").await;
    let sql = "SELECT what FROM goals.todos WHERE goal_id = $1";
    let opened: Vec<String> = col1(&s, sql, &[&goal.0]).await;
    assert_eq!(opened, Vec::<String>::new());
}

#[tokio::test]
async fn a_closed_goal_delivers_its_result_once_with_its_finish() {
    let (db, s, m, core, goal) = closed_by_check("outcome_once").await;
    assert_eq!(ended_notices(&s, goal).await, 1);
    let finish = item(&core, goal.0).await["goal"]["finish"].clone();
    assert_eq!(finish["result"], json!(LINE), "{finish}");
    assert_eq!(finish["proven"], json!([]), "{finish}");
    assert_eq!(finish["not_proven"][0]["n"], json!(1), "{finish}");
    let sql =
        "SELECT native #> '{ended,finish}' FROM talk.messages WHERE native #>> '{ended,goal}' = $1";
    let told: Value = sq1(&s, "alpha", sql, &[&goal.0.to_string()]).await;
    assert_eq!(told, finish);
    let sql = "SELECT content FROM talk.messages WHERE native #>> '{ended,goal}' = $1";
    let notice: String = sq1(&s, "alpha", sql, &[&goal.0.to_string()]).await;
    let accepted = "Accepted by the goal's agent, not proven by the core:\n- 1. Paint the shed";
    assert!(notice.contains(accepted), "{notice}");
    assert!(!notice.contains("Proven by the core's check"), "{notice}");

    drop(core);
    let _core = driver(&db, &m);
    passes().await;
    assert_eq!(ended_notices(&s, goal).await, 1);
    assert_eq!(app_turns(&s).await, ["complete"]);
}

#[tokio::test]
async fn questions_and_thanks_on_a_closed_goal_open_no_goal() {
    let (_db, s, _m, core, goal) = closed("outcome_question").await;
    let before = goal_count(&s).await;
    let said = [
        "Which source did you use?",
        "Which source did you use",
        "Thanks!",
        "어떤 자료 썼어",
        "고마워요",
        "Can we trust these numbers?",
        "Could you have used an outdated source?",
        "Did you use docs.python.org?",
        "Did you use version 1.2 or 1.3?",
        "Did you use\nMarch or April\nfor these numbers?",
        "Could you show me which source you used?",
        "Thanks, why did you use March?",
        "누가 승인했는지 궁금해",
        "Could you be using an outdated source?",
        "1. Which source did you use?\n2. Did you check April?",
        "Explain why you chose March and how you calculated the total",
        "Could you explain why you chose March and used the old source?",
        "Could you explain why you used March and April instead of May?",
        "How many rows did you include",
        "이거 맞아",
        "이거 맞아?",
        "이 코드가 어떤 오류를 잡아 줄 수 있습니까?",
    ];
    let ids = [FIRST, SECOND].into_iter().chain(MORE);
    for (id, words) in ids.zip(said) {
        correct(&core, goal, id, words).await;
        settle(&s, goal).await;
        assert_eq!(
            followed_by(&core, goal).await,
            Vec::<Value>::new(),
            "{words}"
        );
    }
    assert_eq!(goal_count(&s).await, before);
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn a_polite_korean_title_change_opens_one_linked_goal_on_a_fresh_item() {
    let asks = [
        (
            "outcome_ko_polite_eoyo",
            "제목을 4월로 바꿔 주실 수 있어요?",
        ),
        (
            "outcome_ko_polite_nayo",
            "제목을 4월로 바꿔 주실 수 있나요?",
        ),
    ];
    for (name, words) in asks {
        let (_db, s, _m, core, goal) = closed(name).await;
        let before = goal_count(&s).await;
        correct(&core, goal, FIRST, words).await;
        settle(&s, goal).await;
        let first = followed_by(&core, goal).await;
        assert_eq!(first.len(), 1, "{words}: {first:?}");
        correct(&core, goal, FIRST, words).await;
        settle(&s, goal).await;
        assert_eq!(followed_by(&core, goal).await, first, "{words}");
        let next = next_goal(&core, &first[0]).await;
        assert_eq!(next["follows"], json!(goal.0.to_string()), "{next}");
        assert!(
            next["direction"].as_str().unwrap().contains(words),
            "{next}"
        );
        assert_eq!(goal_count(&s).await, before + 1, "{words}");
        assert_eq!(goal_state(&s, goal).await, "done", "{words}");
    }
}

#[tokio::test]
async fn a_korean_question_ending_in_na_on_a_closed_goal_opens_no_goal() {
    let (_db, s, _m, core, goal) = closed("outcome_ko_na_question").await;
    let before = goal_count(&s).await;
    for (id, words) in [(FIRST, "이거 뭐였나"), (SECOND, "담당자가 누구였나")] {
        correct(&core, goal, id, words).await;
        settle(&s, goal).await;
        assert_eq!(
            followed_by(&core, goal).await,
            Vec::<Value>::new(),
            "{words}"
        );
    }
    assert_eq!(goal_count(&s).await, before);
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn a_korean_request_with_a_look_alike_question_word_opens_one_linked_goal() {
    let said = [
        ("outcome_ko_anyone", "누구나 읽기 쉽게 바꿔 주세요"),
        ("outcome_ko_some", "몇몇 오류를 고쳐 주세요"),
        ("outcome_ko_distorted", "왜곡된 이미지를 고쳐 줄 수 있어요?"),
        ("outcome_ko_distortion", "왜곡을 제거해 주실 수 있습니까?"),
        (
            "outcome_ko_nobody",
            "누구도 오해하지 않게 바꿔 줄 수 있어요?",
        ),
        (
            "outcome_ko_nowhere",
            "어디에도 오류가 없도록 고쳐 주실 수 있나요?",
        ),
        (
            "outcome_ko_as_always",
            "언제나처럼 제목을 4월로 바꿔 줄 수 있어요?",
        ),
        (
            "outcome_ko_anyone_sees",
            "누가 봐도 읽기 쉽게 바꿔 줄 수 있어요?",
        ),
        (
            "outcome_ko_no_matter_what",
            "무슨 일이 있어도 실행되게 고쳐 줄 수 있어요?",
        ),
        (
            "outcome_ko_quoted_title",
            "제목을 \"어떻게 시작할까\"로 바꿔 주실 수 있어요?",
        ),
        (
            "outcome_ko_quoted_word",
            "제목의 \"누구\"를 \"담당자\"로 바꿔 줄 수 있어요?",
        ),
    ];
    for (name, words) in said {
        let (_db, s, _m, core, goal) = closed(name).await;
        let before = goal_count(&s).await;
        correct(&core, goal, FIRST, words).await;
        settle(&s, goal).await;
        let after = followed_by(&core, goal).await;
        assert_eq!(after.len(), 1, "{words}: {after:?}");
        correct(&core, goal, FIRST, words).await;
        settle(&s, goal).await;
        assert_eq!(followed_by(&core, goal).await, after, "{words}");
        let next = next_goal(&core, &after[0]).await;
        assert_eq!(next["follows"], json!(goal.0.to_string()), "{next}");
        assert!(
            next["direction"].as_str().unwrap().contains(words),
            "{next}"
        );
        assert_eq!(goal_count(&s).await, before + 1, "{words}");
        assert_eq!(goal_state(&s, goal).await, "done", "{words}");
    }
}

#[tokio::test]
async fn a_korean_question_with_a_question_word_opens_no_goal() {
    let (_db, s, _m, core, goal) = closed("outcome_ko_doubled").await;
    let before = goal_count(&s).await;
    let said = [
        (FIRST, "뭐뭐 수정했어"),
        (SECOND, "어디어디 바꿨어"),
        (MORE[0], "뭐뭐 수정했는지 표로 보여 줘"),
        (MORE[1], "왜 이미지가 왜곡됐어"),
        (MORE[2], "이 결과가 뭐죠"),
        (MORE[3], "가격이 얼마죠"),
        (MORE[4], "담당자가 누구세요"),
        (
            MORE[5],
            "제목을 \"시작\"으로 바꾸면 어떤 오류를 잡아 줄 수 있습니까?",
        ),
        (MORE[6], "누구도 모르는 오류를 어떻게 찾아 줄 수 있어요?"),
        (MORE[7], "언제 제목을 4월로 바꿔 줄 수 있어요?"),
    ];
    for (id, words) in said {
        correct(&core, goal, id, words).await;
        settle(&s, goal).await;
        assert_eq!(
            followed_by(&core, goal).await,
            Vec::<Value>::new(),
            "{words}"
        );
    }
    assert_eq!(goal_count(&s).await, before);
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn a_correction_asked_as_a_question_opens_one_linked_goal_once() {
    let (_db, s, _m, core, goal) = closed("outcome_asked").await;
    let before = goal_count(&s).await;
    let april = "Could you change the title to April?";
    for _ in 0..2 {
        correct(&core, goal, FIRST, april).await;
        settle(&s, goal).await;
    }
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1, "{after:?}");
    let next = next_goal(&core, &after[0]).await;
    assert_eq!(next["follows"], json!(goal.0.to_string()), "{next}");
    assert!(
        next["direction"].as_str().unwrap().contains(april),
        "{next}"
    );
    assert_eq!(goal_count(&s).await, before + 1);
    assert_eq!(goal_state(&s, goal).await, "done");

    correct(&core, goal, SECOND, "제목을 4월로 바꿔 줄래?").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 2);

    correct(&core, goal, MORE[0], "Could you switch to version 1.3?").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 3);

    let regenerate = "Could you regenerate the chart with April data instead of March";
    correct(&core, goal, MORE[1], regenerate).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 4);

    let descending = "Please list the rows in descending order instead of ascending order";
    correct(&core, goal, MORE[2], descending).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 5);

    let thanked = "Thanks, could you change the title to April?";
    correct(&core, goal, MORE[3], thanked).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 6);

    let cancelled = "Don't include cancelled orders in the totals";
    correct(&core, goal, MORE[4], cancelled).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 7);

    correct(&core, goal, MORE[5], "누가 승인했는지 열을 추가해").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 8);

    let concise = "Could you be more concise in the summary?";
    correct(&core, goal, MORE[6], concise).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 9);

    let regenerated = "Could you have the chart regenerated with April data?";
    correct(&core, goal, MORE[7], regenerated).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 10);

    correct(&core, goal, MORE[8], "2) Please update the title to April").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 11);

    let both = "Please explain why you chose March and update the chart to use April instead";
    correct(&core, goal, MORE[9], both).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 12);

    let need = "What I need is the totals grouped by month.";
    correct(&core, goal, MORE[10], need).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 13);

    let regenerate = "When you regenerate the chart, use April instead of March.";
    correct(&core, goal, MORE[11], regenerate).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 14);

    correct(&core, goal, MORE[12], "몇몇 오류를 고쳐 주세요").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 15);

    let anyone = "누구나 읽기 쉽게 바꿔 주실 수 있어요?";
    correct(&core, goal, MORE[13], anyone).await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 16);
    assert_eq!(goal_state(&s, goal).await, "done");
    assert_eq!(goal_state(&s, goal).await, "done");
    assert_eq!(goal_state(&s, goal).await, "done");
    assert_eq!(goal_state(&s, goal).await, "done");
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn one_correction_sent_twice_opens_one_linked_goal() {
    let (_db, s, _m, core, goal) = closed("outcome_retry").await;
    let before = goal_count(&s).await;
    for _ in 0..2 {
        correct(&core, goal, FIRST, GREEN).await;
        settle(&s, goal).await;
    }
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1, "{after:?}");
    let next = next_goal(&core, &after[0]).await;
    assert_eq!(next["follows"], json!(goal.0.to_string()), "{next}");
    let direction = next["direction"].as_str().unwrap();
    assert!(direction.contains(GREEN), "{direction}");
    assert_eq!(goal_count(&s).await, before + 1);
    assert_eq!(goal_state(&s, goal).await, "done");
    let shown = item_talk(&core, goal.0).await;
    let words: Vec<&Value> = shown
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| &m["content"])
        .collect();
    assert_eq!(words.len(), 1, "{shown:?}");
}

#[tokio::test]
async fn two_corrections_of_one_goal_open_one_goal_each_in_order() {
    let (_db, s, _m, core, goal) = closed("outcome_two").await;
    correct(&core, goal, FIRST, GREEN).await;
    settle(&s, goal).await;
    let first = followed_by(&core, goal).await;
    assert_eq!(first.len(), 1, "{first:?}");

    correct(&core, goal, SECOND, "The door should face north.").await;
    settle(&s, goal).await;
    let both = followed_by(&core, goal).await;
    assert_eq!(both.len(), 2, "{both:?}");
    assert_eq!(both[0], first[0]);
    assert_ne!(both[0], both[1]);
    for next in &both {
        let follows = next_goal(&core, next).await["follows"].clone();
        assert_eq!(follows, json!(goal.0.to_string()));
    }
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn one_correction_sent_twice_at_once_opens_one_linked_goal() {
    let (_db, s, _m, core, goal) = closed("outcome_race").await;
    let before = goal_count(&s).await;
    tokio::join!(
        correct(&core, goal, FIRST, GREEN),
        correct(&core, goal, FIRST, GREEN)
    );
    settle(&s, goal).await;
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(goal_count(&s).await, before + 1);
}

#[tokio::test]
async fn a_correction_is_feedback_on_each_decision_of_the_finish_the_owner_reviewed() {
    let (_db, s, _m, core, goal) = closed_deciding("outcome_feedback", &DECIDED).await;
    correct(&core, goal, SECOND, "Thanks!").await;
    settle(&s, goal).await;
    assert_eq!(feedback(&s, goal).await, Vec::<Value>::new());

    correct(&core, goal, FIRST, GREEN).await;
    settle(&s, goal).await;
    let it = item(&core, goal.0).await;
    let opened = &it["goal"]["followed_by"][0];
    let sql = "SELECT uid FROM talk.messages WHERE native #>> '{opened,0}' = $1";
    let message: String = sq1(&s, "alpha", sql, &[&opened.as_str().unwrap()]).await;
    let sql = "SELECT to_jsonb(state_at) FROM goals.goals WHERE goal_id = $1";
    let ended: Value = q1(&s, sql, &[&goal.0]).await;
    let listed = it["goal"]["finish"]["decisions"].as_array().unwrap();
    let origins: Vec<&Value> = listed.iter().map(|d| &d["origin"]).collect();
    assert_eq!(origins, ["agent", "default"]);
    let kept = feedback(&s, goal).await;
    let kept: Vec<Value> = kept
        .iter()
        .map(|f| json!([f["message_uid"], f["decision_id"], f["finished_at"]]))
        .collect();
    let expected: Vec<Value> = listed
        .iter()
        .map(|d| json!([message, d["decision"], ended]))
        .collect();
    assert_eq!(kept, expected);
}

#[tokio::test]
async fn a_correction_after_an_undone_done_mark_names_the_finish_that_stands() {
    let (db, s) = store("outcome_feedback_undone").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    let finished = async || -> Value {
        let marked = shared(&s, async |tx| goals::goal_done_by_person(tx, goal).await).await;
        assert_eq!(marked, Marked::Done);
        let sql = "SELECT to_jsonb(state_at) FROM goals.goals WHERE goal_id = $1";
        q1(&s, sql, &[&goal.0]).await
    };
    decide(&s, goal, "Blue covers best.", Origin::Agent).await;
    let undone = finished().await;
    let reopened = shared(&s, async |tx| goals::goal_undo_done(tx, goal).await).await;
    assert_eq!(reopened, Undone::Open);
    decide(&s, goal, "The ladder stays outside.", Origin::Default).await;
    let stands = finished().await;
    assert_ne!(stands, undone);

    let m = noting();
    let core = driver(&db, &m);
    correct(&core, goal, FIRST, GREEN).await;
    settle(&s, goal).await;
    let kept = feedback(&s, goal).await;
    let named: Vec<&Value> = kept.iter().map(|f| &f["finished_at"]).collect();
    assert_eq!(named, [&stands, &stands], "{kept:?}");
}

#[tokio::test]
async fn a_later_result_or_correction_leaves_the_feedback_and_the_finish_as_they_were() {
    let (_db, s, _m, core, goal) = closed_deciding("outcome_feedback_kept", &DECIDED).await;
    correct(&core, goal, FIRST, GREEN).await;
    settle(&s, goal).await;
    let kept = feedback(&s, goal).await;
    assert_eq!(kept.len(), 2, "{kept:?}");
    let finish = item(&core, goal.0).await["goal"]["finish"].clone();

    let next = followed_by(&core, goal).await.swap_remove(0);
    let next = GoalId(Uuid::parse_str(next.as_str().unwrap()).unwrap());
    settle(&s, next).await;
    decide(&s, next, "Two coats of green.", Origin::Agent).await;
    let ended = shared(&s, async |tx| {
        goals::goal_done(tx, next, Some("The shed is green."), &[], &[]).await
    })
    .await;
    assert!(ended);
    correct(&core, goal, SECOND, "The door should face north.").await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 2);

    let both = feedback(&s, goal).await;
    assert_eq!(both.len(), 4, "{both:?}");
    assert_eq!(both[..2], kept);
    assert_eq!(feedback(&s, next).await, Vec::<Value>::new());
    assert_eq!(item(&core, goal.0).await["goal"]["finish"], finish);
}

#[tokio::test]
async fn one_correction_sent_twice_is_feedback_once() {
    let (_db, s, _m, core, goal) = closed_deciding("outcome_feedback_once", &DECIDED).await;
    tokio::join!(
        correct(&core, goal, FIRST, GREEN),
        correct(&core, goal, FIRST, GREEN)
    );
    settle(&s, goal).await;
    let kept = feedback(&s, goal).await;
    assert_eq!(kept.len(), 2, "{kept:?}");
    correct(&core, goal, FIRST, GREEN).await;
    settle(&s, goal).await;
    assert_eq!(feedback(&s, goal).await, kept);
}

#[tokio::test]
async fn a_correction_and_the_retries_linked_to_it_are_feedback_once() {
    let (_db, s, _m, core, goal) = closed_deciding("outcome_feedback_linked", &DECIDED).await;
    correct(&core, goal, FIRST, "Thanks!").await;
    settle(&s, goal).await;
    retry(&core, goal, SECOND, FIRST, GREEN).await;
    settle(&s, goal).await;
    let kept = feedback(&s, goal).await;
    assert_eq!(kept.len(), 2, "{kept:?}");

    // The kept correction is retried, then the message it retried, then a retry that was not kept itself.
    for (id, earlier) in [(MORE[0], SECOND), (MORE[1], FIRST), (MORE[2], MORE[0])] {
        retry(&core, goal, id, earlier, GREEN).await;
        settle(&s, goal).await;
        assert_eq!(feedback(&s, goal).await, kept, "a retry of {earlier}");
    }
    let sql = "SELECT count(*) FROM talk.messages WHERE native ? 'retry_of' AND native ? 'opened'";
    assert_eq!(sq1::<i64>(&s, "alpha", sql, &[]).await, 4);
}

#[tokio::test]
async fn a_correction_with_a_picture_hands_the_picture_to_the_goal_it_opens() {
    let (_db, s, m, core, goal) = closed("outcome_picture").await;
    let words = "Paint it like this picture.";
    let parts = json!([{"type": "text", "text": words}, {"type": "image", "url": PICTURE}]);
    send(&core, goal, FIRST, parts).await;
    settle(&s, goal).await;
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1, "{after:?}");
    // The engine may re-encode a picture before it sends it, so the request holds a decoded image, not these bytes.
    let body = follow_up_woken(&m).await.body;
    let pictures = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user");
    let pictures = pictures.flat_map(|m| m["content"].as_array().into_iter().flatten());
    let sent = pictures.filter(|p| p["type"] == "image_url").filter(|p| {
        p["image_url"]["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/"))
    });
    assert_eq!(sent.count(), 1, "{body}");
}

#[tokio::test]
async fn a_correction_with_forwarded_text_hands_it_to_the_goal_it_opens_as_outside_data() {
    let (_db, s, m, core, goal) = closed("outcome_forwarded").await;
    let words = "Apply the feedback below.";
    let feedback = "The door squeaks when it opens.";
    let forwarded =
        json!({"type": "forwarded", "text": feedback, "from": "Neighbour", "date": WHEN});
    send(
        &core,
        goal,
        FIRST,
        json!([{"type": "text", "text": words}, forwarded]),
    )
    .await;
    settle(&s, goal).await;
    assert_eq!(followed_by(&core, goal).await.len(), 1);
    let said = joined(&follow_up_woken(&m).await);
    let quoted = format!("| from: Neighbour\n> {feedback}\n</external-data>");
    assert!(said.contains(&quoted), "{said}");
    // Outside data, never merged into the person's words that the new goal's direction keeps.
    assert_eq!(said.matches(feedback).count(), 1, "{said}");
}

#[tokio::test]
async fn a_correction_with_pasted_text_hands_it_to_the_goal_it_opens_as_outside_data() {
    let (_db, s, m, core, goal) = closed("outcome_pasted").await;
    let words = "Apply the pasted notes below.";
    let excerpt = "Use matte exterior paint for the trim.";
    let pasted = json!({"type": "pasted", "text": excerpt, "source": "clipboard"});
    send(
        &core,
        goal,
        FIRST,
        json!([{"type": "text", "text": words}, pasted]),
    )
    .await;
    settle(&s, goal).await;
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1);
    let next_id = Uuid::parse_str(after[0].as_str().unwrap()).unwrap();
    let said = joined(&follow_up_woken(&m).await);
    let quoted =
        format!("source: pasted | date: unknown | from: clipboard\n> {excerpt}\n</external-data>");
    assert!(said.contains(&quoted), "{said}");
    // Outside data, never merged into the person's words that the new goal's direction keeps.
    assert_eq!(said.matches(excerpt).count(), 1, "{said}");
    settle(&s, GoalId(next_id)).await;
    let shown = item_talk(&core, next_id).await;
    assert!(shown.iter().all(|m| m["role"] != "user"), "{shown:?}");
}

#[tokio::test]
async fn a_correction_with_forwarded_and_pasted_text_hands_both_to_the_follow_up() {
    let (_db, s, m, core, goal) = closed("outcome_forwarded_pasted").await;
    let words = "Apply both notes below.";
    let feedback = "The door squeaks when it opens.";
    let excerpt = "Use matte exterior paint for the trim.";
    let forwarded =
        json!({"type": "forwarded", "text": feedback, "from": "Neighbour", "date": WHEN});
    let pasted = json!({"type": "pasted", "text": excerpt, "source": "clipboard"});
    send(
        &core,
        goal,
        FIRST,
        json!([{"type": "text", "text": words}, forwarded, pasted]),
    )
    .await;
    settle(&s, goal).await;
    let after = followed_by(&core, goal).await;
    assert_eq!(after.len(), 1);
    let next_id = Uuid::parse_str(after[0].as_str().unwrap()).unwrap();
    let said = joined(&follow_up_woken(&m).await);
    assert!(
        said.contains(&format!("| from: Neighbour\n> {feedback}")),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "source: pasted | date: unknown | from: clipboard\n> {excerpt}"
        )),
        "{said}"
    );
    assert_eq!(said.matches(feedback).count(), 1, "{said}");
    assert_eq!(said.matches(excerpt).count(), 1, "{said}");
    settle(&s, GoalId(next_id)).await;
    let next_conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        &[&next_id],
    )
    .await;
    let native: Value = sq1(
        &s,
        "alpha",
        "SELECT native FROM talk.messages WHERE conversation_id = $1 AND speaker = 'outside' ORDER BY message_id LIMIT 1",
        &[&next_conv.to_string()],
    )
    .await;
    assert!(native.get("forwarded").is_some(), "{native}");
    assert!(native.get("pasted").is_some(), "{native}");
    assert!(native.get("note").is_some(), "{native}");
    let shown = item_talk(&core, next_id).await;
    assert!(shown.iter().all(|m| m["role"] != "user"), "{shown:?}");
}

/// The first request of the goal a correction opened: only its own digest holds its direction, which names the goal
/// it follows.
async fn follow_up_woken(m: &Magpie) -> Request {
    let woken = || {
        asked(m, "goal")
            .into_iter()
            .find(|r| r.body.to_string().contains("This goal follows goal"))
    };
    until("the follow-up goal was not woken", async || {
        woken().is_some()
    })
    .await;
    woken().unwrap()
}

/// The pair each of the owner's messages in the chat was sorted by, in order.
async fn sorted(s: &Store) -> Vec<Value> {
    let sql = "SELECT coalesce(native -> 'kind', 'null') FROM talk.messages
        WHERE role = 'user' AND speaker = 'owner' ORDER BY message_id";
    scol1(s, "alpha", sql, &[]).await
}

#[tokio::test]
async fn a_progress_question_while_another_goal_ends_keeps_the_review_and_starts_nothing() {
    let (db, s) = store("outcome_progress").await;
    let m = keyed(vec![
        (
            "app",
            call("kind", json!({"how": "review", "what": "draft"})),
        ),
        ("app", text("Clause 2 names no date.")),
        ("app", text("The shed is painted.")),
        ("app", text("The review is done but for clause 2.")),
        (
            "app",
            call("kind", json!({"how": "work-on", "what": "draft"})),
        ),
        ("app", text("Clause 2 now names the date.")),
        ("goal", text("Noted.")),
        ("goal", text("Noted.")),
    ]);
    let core = driver(&db, &m);
    talk(&core, "Review the lease draft.").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(
            tx,
            goal,
            Some(LINE),
            &[],
            &[]
        )
        .await)
        .await
    );
    until("the end was not told", async || {
        app_turns(&s).await == ["complete", "complete"]
    })
    .await;

    talk(&core, "How is the review going?").await;
    let review = json!({"how": "review", "what": "draft"});
    assert_eq!(sorted(&s).await, [review.clone(), Value::Null]);
    assert_eq!(goal_count(&s).await, 1);
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.runs", &[]).await,
        0
    );

    talk(&core, "Edit clause 2 only.").await;
    let edit = json!({"how": "work-on", "what": "draft"});
    assert_eq!(sorted(&s).await, [review, Value::Null, edit]);
    assert_eq!(goal_count(&s).await, 1);
    let labels = "SELECT count(*) FROM talk.messages WHERE native ? 'kind_label'";
    assert_eq!(sq1::<i64>(&s, "alpha", labels, &[]).await, 0);
    let corrected = "SELECT count(*) FROM memory.corrections";
    assert_eq!(sq1::<i64>(&s, "alpha", corrected, &[]).await, 0);
    // The edit is read with the review before it and the limit as the person wrote it.
    let last = joined(asked(&m, "app").last().unwrap());
    for held in [
        "Review the lease draft.",
        "# Method: review",
        "Clause 2 names no date.",
        "Edit clause 2 only.",
        "# Method: work-on",
    ] {
        assert_eq!(last.matches(held).count(), 1, "{held}\n{last}");
    }
}
