use std::time::{Duration, Instant};

use crate::common::*;
use lina_core::goals::{Answer, Answered, EndedBy, Source, Stand, TodoId};

const QUEUED: &str = "queued: Collect vendors";
const SHADE: &str = "Which shade?";

async fn wakes(s: &Store, goal: GoalId) -> i32 {
    let sql = "SELECT wakes FROM goals.goals WHERE goal_id = $1";
    q1(s, sql, &[&goal.0]).await
}
async fn waiting(s: &Store, goal: GoalId) -> Stand {
    let dl = Instant::now() + Duration::from_secs(40);
    loop {
        let now = stand(s, goal).await;
        if now.reading == Reading::Waiting && now.detail.iter().any(|l| l == QUEUED) {
            return now;
        }
        assert!(Instant::now() < dl, "the goal reads {now:?}, not {QUEUED}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
fn qtodo<'a>(goal: Option<GoalId>, what: &'a str, key: &'a str) -> NewTodo<'a> {
    NewTodo {
        why: "the run is queued",
        recommend: "Say which",
        once_key: Some(key),
        ..new_todo(goal, what)
    }
}
async fn open_with_tasks(s: &Store, titles: &[&str]) -> (GoalId, Vec<TaskId>) {
    let tasks: Vec<_> = titles.iter().map(|t| new_task(t, other())).collect();
    let (goal, _, ids) = open_goal(s, "alpha", "Paint the room", "do it well", &tasks).await;
    (goal, ids)
}
fn shade(goal: GoalId, task: Option<TaskId>, judgement: bool) -> NewTodo<'static> {
    NewTodo {
        task,
        recommend: "Grey",
        judgement,
        ..new_todo(Some(goal), SHADE)
    }
}
async fn ask(s: &Store, new: NewTodo<'static>) -> TodoId {
    let a = alpha();
    shared(s, async |tx| {
        if let Some(t) = goals::todo_ask_again(tx, &a, new).await? {
            return Ok(t);
        }
        Ok(goals::todo_open(tx, &a, new).await?.unwrap())
    })
    .await
}

#[tokio::test]
async fn the_persons_answer_wakes_a_goal_that_reads_waiting() {
    let (db, s) = store("goal_waiting_answer").await;
    let (goal, conv, _) = one_task(&s).await;
    let fabric = open_todo(&s, "alpha", qtodo(Some(goal), "Pick a fabric", "fabric")).await;
    let shade = open_todo(&s, "alpha", qtodo(Some(goal), "Pick a shade", "shade")).await;

    let m = keyed(vec![("goal", text("Linen it is."))]);
    let core = driver(&db, &m);
    let wait = waiting(&s, goal).await;
    assert!(wait.detail.iter().any(|l| l.contains("Pick a fabric")));
    assert!(
        wait.detail.iter().any(|l| l.contains("Pick a shade")),
        "{wait:?}"
    );
    assert_eq!((asked(&m, "goal").len(), wakes(&s, goal).await), (0, 0));

    answer_item(&core, fabric.0, "Linen").await;
    wait_asked(&m, "goal", 1).await;
    let exp = [
        "Pick a fabric -> Linen (person)",
        "Why you are woken: a to-do of this goal was answered",
        "Pick a shade",
    ];
    assert_contains_all(&wake_msg(&m, 0), &exp);
    assert_eq!(wakes(&s, goal).await, 0);
    let still = stand(&s, goal).await;
    assert_eq!(still.reading, Reading::Waiting);
    assert!(still.detail.iter().any(|l| l == QUEUED), "{still:?}");
    assert_eq!(todo_state(&s, shade.0).await, "open");

    wait_settled(&s, conv).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!((asked(&m, "goal").len(), wakes(&s, goal).await), (1, 0));
}

#[tokio::test]
async fn an_answer_to_a_goal_turns_card_reaches_the_goal_with_its_digest() {
    let (db, s) = store("goal_turn_card_answer").await;
    let (_, conv, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let key = format!("question:{conv}:clarify:ab12");
    let card = open_todo(&s, "alpha", qtodo(None, "Which city?", &key)).await;
    let m = keyed(vec![("goal", text("Lisbon it is."))]);
    let core = Core::start(&db, &m);

    answer_item(&core, card.0, "Lisbon").await;
    wait_asked(&m, "goal", 1).await;
    let sent = joined(&asked(&m, "goal")[0]);
    let d = sent.find("Goal: Find chair vendors");
    let a = sent.find("My answer to \"Which city?\": Lisbon");
    assert!(matches!((d, a), (Some(d), Some(a)) if d < a), "{sent}");
}

#[tokio::test]
async fn a_session_that_closes_its_own_question_leaves_no_answer_and_asks_again_in_place() {
    let (db, s) = store("goal_close_own_question").await;
    let (goal, conv, _) = one_task(&s).await;
    let fabric = open_todo(&s, "alpha", qtodo(Some(goal), "Pick a fabric", "fabric")).await;
    let size = open_todo(&s, "alpha", qtodo(Some(goal), "Pick a size", "size")).await;
    let nt = NewTodo {
        recommend: "Grey",
        ..new_todo(Some(goal), SHADE)
    };
    let qid = open_todo(&s, "alpha", nt).await.0;
    let reopen = json!({"what": SHADE, "why": "the paint waits on it", "recommend": "Grey"});
    let m = keyed(vec![
        ("goal", close_todo(qid, "답은 아직 없음", "evidence")),
        ("goal", text("Waiting.")),
        ("goal", call("todo_open", reopen)),
        ("goal", text("Asked again.")),
    ]);
    let core = driver(&db, &m);

    answer_item(&core, fabric.0, "Linen").await;
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;

    let q = "SELECT concat_ws('|', state, coalesce(answer, '-'), coalesce(note, '-'), coalesce(ended_by, '-')) FROM goals.todos WHERE todo_id = $1";
    let got: String = q1(&s, q, &[&qid]).await;
    assert_eq!(got, "done|-|답은 아직 없음|agent");

    let read = item(&core, qid).await;
    let t = &read["todo"];
    assert!(t["answer"].is_null(), "{read}");
    assert_eq!(
        (&t["note"], &t["answered_by"]),
        (&json!("답은 아직 없음"), &json!("agent"))
    );

    answer_item(&core, size.0, "Large").await;
    wait_asked(&m, "goal", 4).await;
    wait_settled(&s, conv).await;

    let wsql = "SELECT todo_id, state, answer FROM goals.todos WHERE goal_id = $1 AND what = 'Which shade?'";
    let rows = query(&s, wsql, &[&goal.0]).await;
    assert_eq!(rows.len(), 1, "a second to-do was opened");
    assert_eq!(rows[0].get::<_, Uuid>("todo_id"), qid);
    assert_eq!(rows[0].get::<_, String>("state"), "open");
    assert_eq!(rows[0].get::<_, Option<String>>("answer"), None);

    let id = qid.to_string();
    let last = asked(&m, "goal").pop().unwrap();
    let ms = last.body["messages"].as_array().unwrap();
    assert!(
        ms.iter()
            .any(|x| x["role"] == "tool" && content(x).contains(&id)),
        "no tool result names {id}"
    );
}

#[tokio::test]
async fn a_close_on_the_persons_earlier_word_takes_no_words_of_this_turn() {
    let (db, s) = store("goal_close_earlier").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Plan the pottery class", "do it well", &[]).await;
    shared(&s, async |tx| {
        goals::goal_stop(tx, goal, "it used its 40 runs").await
    })
    .await;
    let new = NewTodo {
        why: "the booking waits on it",
        recommend: "Say which",
        ..new_todo(Some(goal), "Which class time?")
    };
    let todo = open_todo(&s, "alpha", new).await;

    let words = "The budget is 200,000 a month.";
    let line = "Tuesdays at 6, as the person chose earlier";
    let magpie = keyed(vec![
        ("app", text("The class is stopped.")),
        ("app", close_todo(todo.0, line, "earlier")),
        ("app", text("Noted.")),
        ("goal", text("The time is set.")),
    ]);
    let core = driver(&db, &magpie);
    wait_app_complete(&s).await;
    talk(&core, words).await;
    wait_asked(&magpie, "goal", 1).await;

    let read = item(&core, todo.0).await;
    let t = &read["todo"];
    assert!(t["answer"].is_null(), "{read}");
    assert_eq!(
        (&t["note"], &t["answered_by"], &t["answer_source"]),
        (&json!(line), &json!("agent"), &json!("earlier"))
    );
    let sql = "SELECT concat_ws(' | ', origin, message_id, sentence) FROM goals.decisions WHERE todo_id = $1";
    let decision: String = sq1(&s, "alpha", sql, &[&todo.0]).await;
    assert_eq!(decision, format!("agent | Which class time? -> {line}"));

    let body = digest(&magpie, 0);
    let exp = format!("Decided:\n- Which class time? -> {line} (agent)\n");
    assert!(body.contains(&exp), "{body}");
    assert!(
        !body.contains("Open to-dos:") && !body.contains("200,000"),
        "{body}"
    );
}

#[tokio::test]
async fn a_judgement_asked_again_is_not_ended_by_the_rest() {
    let (_db, s) = store("goal_reask_judgement").await;
    let (goal, _) = open_with_tasks(&s, &["Mix the paint"]).await;
    let question = ask(&s, shade(goal, None, false)).await;
    let sz = NewTodo {
        what: "Pick a size",
        recommend: "Large",
        ..shade(goal, None, false)
    };
    let size = ask(&s, sz).await;
    let src = EndedBy::Agent(Source::Evidence);
    let note = Some("답은 아직 없음");
    shared(&s, async |tx| {
        goals::todo_close(tx, question, None, src, note).await
    })
    .await;

    assert_eq!(ask(&s, shade(goal, None, true)).await, question);
    let ans = shared(&s, async |tx| {
        goals::todo_answer(tx, size, Answer::Rest).await
    })
    .await;
    assert_eq!(ans, Answered::Ended(vec![size]));
    let sql = "SELECT state, judgement FROM goals.todos WHERE todo_id = $1";
    let (state, judgement): (String, bool) = row2(&s, sql, &[&question.0]).await;
    assert_eq!((state.as_str(), judgement), ("open", true));
}

#[tokio::test]
async fn the_same_words_on_another_task_hold_that_task() {
    let (db, s) = store("goal_reask_task").await;
    let (goal, tasks) =
        open_with_tasks(&s, &["Mix the paint", "Paint the wall", "Buy brushes"]).await;
    let first = ask(&s, shade(goal, Some(tasks[0]), false)).await;
    let second = ask(&s, shade(goal, Some(tasks[1]), false)).await;
    assert_ne!(second, first);

    let sql = "SELECT todo_id, task_id FROM goals.todos WHERE what = $1 AND state = 'open' ORDER BY created_at, todo_id";
    let open: Vec<(Uuid, Option<Uuid>)> = rows2(&s, sql, &[&SHADE]).await;
    assert_eq!(
        open,
        [(first.0, Some(tasks[0].0)), (second.0, Some(tasks[1].0))]
    );

    let _core = driver(&db, &Magpie::start(Vec::new()));
    let rsql = "SELECT count(*) FROM goals.runs WHERE task_id = $1";
    let runs_n = async |t: TaskId| q1::<i64>(&s, rsql, &[&t.0]).await;
    until("the free task never started", async || {
        runs_n(tasks[2]).await > 0
    })
    .await;
    assert_eq!((runs_n(tasks[1]).await, runs_n(tasks[0]).await), (0, 0));
}

#[tokio::test]
async fn a_question_asked_again_takes_a_given_due_date_and_keeps_its_own_otherwise() {
    let (_db, s) = store("goal_reask_due").await;
    let (goal, _) = open_with_tasks(&s, &["Mix the paint"]).await;
    let ymd = |m, d| chrono::NaiveDate::from_ymd_opt(2026, m, d).unwrap();
    let dsql = "SELECT due::text FROM goals.todos WHERE todo_id = $1";
    let due = async |todo: TodoId| q1::<Option<String>>(&s, dsql, &[&todo.0]).await;
    let question = ask(&s, shade(goal, None, false)).await;
    assert_eq!(due(question).await, None);
    let d1 = NewTodo {
        due: Some(ymd(12, 10)),
        ..shade(goal, None, false)
    };
    assert_eq!(ask(&s, d1).await, question);
    assert_eq!(due(question).await.as_deref(), Some("2026-12-10"));
    ask(&s, shade(goal, None, false)).await;
    assert_eq!(due(question).await.as_deref(), Some("2026-12-10"));
    let d2 = NewTodo {
        due: Some(ymd(12, 20)),
        ..shade(goal, None, false)
    };
    ask(&s, d2).await;
    assert_eq!(due(question).await.as_deref(), Some("2026-12-20"));
}
