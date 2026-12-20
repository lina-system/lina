//! A goal session that meets a known model limit waits for the reset instead of spending its tries (lina#1677). The
//! stored reset is the clock: a test moves it into the past instead of waiting for it.

use std::time::SystemTime;

use crate::common::*;
use lina_core::goals::EndedBy;

const HOUR: u64 = 3600;
const RESET: &str = "SELECT floor(extract(epoch FROM max(resets_at)))::bigint FROM talk.turns
    WHERE conversation_id = $1 AND cause = 'limit'";
const PASSED: &str =
    "UPDATE goals.goals SET limit_until = now() - interval '1 second' WHERE goal_id = $1";
const TRIES: &str = "SELECT wake_tries FROM goals.goals WHERE goal_id = $1";
const STUCK: &str = "SELECT what, why FROM goals.todos WHERE goal_id = $1 AND what = 'stuck'";
const UNKNOWN_ACT: &str = "INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state)
    SELECT gen_random_uuid(), r.task_id, r.run_id, repeat('a', 64), 'submit', 'Sent the form', false, 'outcome_unknown'
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1";
const ACTS: &str = "SELECT a.state, a.attempt FROM goals.acts a JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1";
const STATES: &str = "SELECT state FROM talk.turns WHERE conversation_id = $1 ORDER BY seq";

fn limited(hours: u64) -> (&'static str, Reply) {
    ("goal", Reply::Limited(hours * HOUR))
}

/// Returns once the driver has made `n` whole passes: each queues the run of a goal opened after the one before it.
async fn driven(s: &Store, n: usize) {
    for _ in 0..n {
        let (_, _, task) = one_task(s).await;
        wait_runs(s, task, 1).await;
    }
}

async fn at_limit(s: &Store, m: &Magpie, conv: Uuid, turns: usize) {
    until("the goal turn did not meet the limit", async || {
        let states: Vec<String> = scol1(s, "alpha", STATES, &[&conv]).await;
        states.len() == turns && states.last().is_some_and(|state| state == "failed")
    })
    .await;
    assert_eq!(asked(m, "goal").len(), turns);
}

/// The goal reads waiting until the reset, and neither passes nor a wake count nor a question came of the wait.
async fn waits(s: &Store, m: &Magpie, goal: GoalId, conv: Uuid, turns: usize) {
    driven(s, 3).await;
    assert_eq!(asked(m, "goal").len(), turns);
    let reset: i64 = sq1(s, "alpha", RESET, &[&conv]).await;
    let at = chrono::DateTime::from_timestamp(reset, 0).unwrap();
    let line = format!("usage limit until {}", at.format("%Y-%m-%dT%H:%M:%SZ"));
    let now = stand(s, goal).await;
    assert_eq!(now.reading, Reading::Waiting, "{now:?}");
    assert!(now.detail.contains(&line), "{now:?}");
    assert_eq!(q1::<i32>(s, TRIES, &[&goal.0]).await, 0);
    assert!(
        srows2::<String, String>(s, "alpha", STUCK, &[&goal.0])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_planning_wake_at_a_limit_waits_through_a_restart_and_reviews_once_at_the_reset() {
    let (db, s) = store("limit_planning").await;
    let (goal, conv) = reviewed_goal(&s, "Find chair vendors").await;
    let m = keyed(vec![
        limited(5),
        ("goal", gset("stopped", "The list is enough.")),
        ("goal", text("The list is enough.")),
        ("app", text("The vendor search stopped.")),
    ]);
    let core = driver(&db, &m);
    at_limit(&s, &m, conv, 1).await;
    assert_eq!(exec(&s, UNKNOWN_ACT, &[&goal.0]).await, 1);
    waits(&s, &m, goal, conv, 1).await;
    drop(core);
    let core = driver(&db, &m);
    waits(&s, &m, goal, conv, 1).await;
    let reset: i64 = sq1(&s, "alpha", RESET, &[&conv]).await;
    let shown = item(&core, goal.0).await["goal"]["waits"].clone();
    assert_eq!(shown, json!([{"kind": "queued", "until": reset}]));

    // A question falls due while the session waits. It goes ahead with the review, not before it and not beside it.
    let mut question = new_todo(Some(goal), "Which day?");
    question.recommend = "Friday";
    let todo = open_todo(&s, "alpha", question).await;
    shared(&s, async |tx| {
        goals::todo_wait(tx, todo, SystemTime::now()).await
    })
    .await;
    driven(&s, 2).await;
    assert_eq!(todo_state(&s, todo.0).await, "open");
    assert_eq!(asked(&m, "goal").len(), 1);

    assert_eq!(exec(&s, PASSED, &[&goal.0]).await, 1);
    until("the review did not end", async || {
        goal_state(&s, goal).await == "stopped"
    })
    .await;
    wait_settled(&s, conv).await;
    driven(&s, 2).await;
    let states: Vec<String> = scol1(&s, "alpha", STATES, &[&conv]).await;
    assert_eq!(states, ["failed", "complete"]);
    let review = wake_msg(&m, 1);
    assert_contains_all(&review, &["Friday", "Work complete."]);
    let runs = goal_runs(&s, goal).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].state, "accepted");
    let acts: Vec<(String, i32)> = rows2(&s, ACTS, &[&goal.0]).await;
    assert_eq!(acts, [("outcome_unknown".to_owned(), 1)]);
}

#[tokio::test]
async fn an_answer_at_a_limit_reaches_one_review_at_the_reset() {
    for (name, stopped) in [("limit_answer_open", false), ("limit_answer_stopped", true)] {
        let (db, s) = store(name).await;
        let (goal, conv, _) = one_task(&s).await;
        if stopped {
            shared(&s, async |tx| goals::goal_stop(tx, goal, "paused").await).await;
        }
        let todo = open_todo(&s, "alpha", new_todo(Some(goal), "Which city?")).await;
        let later = open_todo(&s, "alpha", new_todo(Some(goal), "Which day?")).await;
        let m = keyed(vec![
            ("app", text("Paused.")),
            limited(5),
            ("goal", text("Lisbon it is.")),
        ]);
        let core = driver(&db, &m);
        answer_item(&core, todo.0, "Lisbon").await;
        at_limit(&s, &m, conv, 1).await;
        driven(&s, 3).await;
        drop(core);
        let _core = driver(&db, &m);
        driven(&s, 3).await;
        assert_eq!(asked(&m, "goal").len(), 1, "{name}");
        assert_eq!(q1::<i32>(&s, TRIES, &[&goal.0]).await, 0);

        let before = goal_runs(&s, goal).await.len();
        shared(&s, async |tx| {
            assert!(goals::todo_close(tx, later, Some("Friday"), EndedBy::Person, None).await?);
            assert_eq!(tx.execute(PASSED, &[&goal.0]).await?, 1);
            Ok(())
        })
        .await;
        wait_asked(&m, "goal", 2).await;
        wait_settled(&s, conv).await;
        driven(&s, 2).await;
        let states: Vec<String> = scol1(&s, "alpha", STATES, &[&conv]).await;
        assert_eq!(states, ["failed", "complete"], "{name}");
        let review = wake_msg(&m, 1);
        for answer in ["Which city? -> Lisbon", "Which day? -> Friday"] {
            assert_eq!(review.matches(answer).count(), 1, "{review}");
        }
        assert_eq!(goal_runs(&s, goal).await.len(), before);
    }
}

#[tokio::test]
async fn a_stop_a_hold_or_a_closure_during_the_wait_wins() {
    let (db, s) = store("limit_stop").await;
    let mut goals_at_limit = Vec::new();
    for title in ["Stop it", "Hold it", "Close it", "Answer it"] {
        goals_at_limit.push(open_goal(&s, "alpha", title, "do it well", &[]).await);
    }
    let [stop, hold, close, answer] = [0, 1, 2, 3].map(|i: usize| goals_at_limit[i].0);
    let asked_before = open_todo(&s, "alpha", new_todo(Some(answer), "Which city?")).await;
    shared(&s, async |tx| {
        goals::todo_close(tx, asked_before, Some("Lisbon"), EndedBy::Person, None).await
    })
    .await;
    let mut replies: Vec<_> = (0..4).map(|_| limited(5)).collect();
    replies.extend((0..4).map(|_| ("app", text("Noted."))));
    let m = keyed(replies);
    let _core = driver(&db, &m);
    for (_, conv, _) in &goals_at_limit {
        until("a goal did not meet the limit", async || {
            scol1::<String>(&s, "alpha", STATES, &[conv]).await == ["failed"]
        })
        .await;
    }
    driven(&s, 2).await;
    assert_eq!(asked(&m, "goal").len(), 4);
    shared(&s, async |tx| {
        assert!(goals::goal_stop(tx, stop, "paused").await?);
        assert!(goals::goal_stop(tx, answer, "paused").await?);
        assert!(goals::goal_done(tx, close, Some("Closed."), &[], &[]).await?);
        Ok(())
    })
    .await;
    open_todo(&s, "alpha", new_todo(Some(hold), "Which colour?")).await;
    for goal in [stop, hold, close, answer] {
        exec(&s, PASSED, &[&goal.0]).await;
    }
    driven(&s, 3).await;
    assert_eq!(asked(&m, "goal").len(), 4);
    assert_eq!(stand(&s, hold).await.reading, Reading::Waiting);
    assert_eq!(stand(&s, stop).await.reading, Reading::Stopped);
    assert_eq!(stand(&s, close).await.reading, Reading::Done);
}

#[tokio::test]
async fn a_wait_spends_no_try_and_three_wakes_without_progress_still_read_stuck() {
    let (db, s) = store("limit_no_progress").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let mut replies = vec![limited(5)];
    replies.extend((0..3).map(|_| ("goal", text("Still looking."))));
    replies.push(("app", text("The search made no progress.")));
    let m = keyed(replies);
    let _core = driver(&db, &m);
    at_limit(&s, &m, conv, 1).await;
    waits(&s, &m, goal, conv, 1).await;
    exec(&s, PASSED, &[&goal.0]).await;
    until("the goal asked nothing", async || {
        !srows2::<String, String>(&s, "alpha", STUCK, &[&goal.0])
            .await
            .is_empty()
    })
    .await;
    let states: Vec<String> = scol1(&s, "alpha", STATES, &[&conv]).await;
    assert_eq!(states, ["failed", "complete", "complete", "complete"]);
}

#[tokio::test]
async fn repeated_limits_stop_at_the_total_wait_and_ask_once() {
    let (db, s) = store("limit_total").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let mut replies: Vec<_> = [5, 5, 5, 5, 5].map(limited).into();
    replies.push(("goal", gset("stopped", "Enough.")));
    replies.push(("goal", text("Enough.")));
    replies.extend((0..3).map(|_| ("app", text("The model limit did not reset in time."))));
    let m = keyed(replies);
    let core = driver(&db, &m);
    for turns in 1..=4 {
        at_limit(&s, &m, conv, turns).await;
        assert_eq!(stand(&s, goal).await.reading, Reading::Waiting);
        assert_eq!(q1::<i32>(&s, TRIES, &[&goal.0]).await, 0);
        exec(&s, PASSED, &[&goal.0]).await;
    }
    // The fifth wait would bring the total to 25 hours.
    at_limit(&s, &m, conv, 5).await;
    until("the goal asked nothing", async || {
        !srows2::<String, String>(&s, "alpha", STUCK, &[&goal.0])
            .await
            .is_empty()
    })
    .await;
    driven(&s, 3).await;
    let asks: Vec<(String, String)> = srows2(&s, "alpha", STUCK, &[&goal.0]).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert!(asks[0].1.contains("would pass 24 hours"), "{asks:?}");
    assert_eq!(asked(&m, "goal").len(), 5);

    // The person's answer is new evidence, so the session gets its review.
    let sql = "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND what = 'stuck'";
    let todo: Uuid = sq1(&s, "alpha", sql, &[&goal.0]).await;
    answer_item(&core, todo, "change").await;
    until("the answer woke nothing", async || {
        goal_state(&s, goal).await == "stopped"
    })
    .await;
}

#[tokio::test]
async fn words_told_at_a_limit_stay_untold_and_another_model_does_not_wait() {
    let (db, s) = store("limit_words").await;
    let (goal, conv, _) = one_task(&s).await;
    let m = keyed(vec![
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        limited(5),
        ("goal", text("Delivery times go into the next brief.")),
    ]);
    let core = driver(&db, &m);
    talk(&core, "Also give me each delivery time.").await;
    at_limit(&s, &m, conv, 1).await;
    waits(&s, &m, goal, conv, 1).await;
    db.lina_core(&["agent", "set", "alpha", "--model", "other-model"]);
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    driven(&s, 2).await;
    let states: Vec<String> = scol1(&s, "alpha", STATES, &[&conv]).await;
    assert_eq!(states, ["failed", "complete"]);
    let review = wake_msg(&m, 1);
    assert_eq!(review.matches("each delivery time").count(), 1, "{review}");
}
