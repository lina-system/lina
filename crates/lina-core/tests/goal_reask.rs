//! A question asked again in place keeps `todo_same`'s rule (lina#1689): a judgement call makes the to-do a judgement,
//! and the same words on another task open a row of their own that holds that task.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Answer, Answered, EndedBy, GoalId, NewTask, NewTodo, OpenedBy, Source, TaskId, TaskKind,
};
use magpie::Magpie;
use server::{Core, GOAL_DRIVER_ON};
use support::Database;
use uuid::Uuid;

const SHADE: &str = "Which shade?";

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

fn task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        done_when: format!("{title}: RESULT.md names notes.md"),
        kind: TaskKind::Other { doer: None },
        brief: format!("{title}, and upload notes.md."),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
        purpose: title.to_owned(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

/// A goal of alpha's with these tasks, in order.
async fn goal(store: &Store, titles: &[&str]) -> (GoalId, Vec<TaskId>) {
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let tasks: Vec<NewTask> = titles.iter().map(|title| task(title)).collect();
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Paint the room",
                "do it well",
                None,
                None,
            )
            .await?;
            let tasks = work::plan_change(transaction, goal, &tasks, &[]).await?;
            Ok((goal, tasks))
        })
        .await
        .unwrap()
}

fn shade(goal: GoalId, task: Option<TaskId>, judgement: bool) -> NewTodo<'static> {
    NewTodo {
        goal: Some(goal),
        task,
        what: SHADE,
        why: "the paint waits on it",
        recommend: "Grey",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement,
        held: false,
        opened_by: OpenedBy::Agent,
    }
}

/// What the session's `todo_open` does with the question: asked again in place, else a row of its own.
async fn ask(store: &Store, new: NewTodo<'static>) -> work::TodoId {
    let agent = AgentId::new("alpha");
    store
        .shared(async |transaction| {
            if let Some(todo) = work::todo_ask_again(transaction, &agent, new).await? {
                return Ok(todo);
            }
            Ok(work::todo_open(transaction, &agent, new).await?.unwrap())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_judgement_asked_again_is_not_ended_by_the_rest() {
    let (_database, store) = store("goal_reask_judgement").await;
    let (goal, _) = goal(&store, &["Mix the paint"]).await;
    let question = ask(&store, shade(goal, None, false)).await;
    let size = ask(
        &store,
        NewTodo {
            what: "Pick a size",
            recommend: "Large",
            ..shade(goal, None, false)
        },
    )
    .await;
    store
        .shared(async |transaction| {
            work::todo_close(
                transaction,
                question,
                None,
                EndedBy::Agent(Source::Evidence),
                Some("답은 아직 없음"),
            )
            .await
        })
        .await
        .unwrap();

    let again = ask(&store, shade(goal, None, true)).await;
    assert_eq!(again, question);
    let answered = store
        .shared(async |transaction| work::todo_answer(transaction, size, Answer::Rest).await)
        .await
        .unwrap();
    assert_eq!(answered, Answered::Ended(vec![size]));
    let (state, judgement): (String, bool) = store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT state, judgement FROM work.todos WHERE todo_id = $1",
                    &[&question.0],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await
        .unwrap();
    assert_eq!((state.as_str(), judgement), ("open", true));
}

#[tokio::test]
async fn the_same_words_on_another_task_hold_that_task() {
    let (database, store) = store("goal_reask_task").await;
    let (goal, tasks) = goal(&store, &["Mix the paint", "Paint the wall", "Buy brushes"]).await;
    let first = ask(&store, shade(goal, Some(tasks[0]), false)).await;
    let second = ask(&store, shade(goal, Some(tasks[1]), false)).await;
    assert_ne!(second, first);

    let open: Vec<(Uuid, Option<Uuid>)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, task_id FROM work.todos WHERE what = $1 AND state = 'open'
                     ORDER BY created_at, todo_id",
                    &[&SHADE],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(
        open,
        [(first.0, Some(tasks[0].0)), (second.0, Some(tasks[1].0))]
    );

    let magpie = Magpie::start(Vec::new());
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runs = async |task: TaskId| -> i64 {
        store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT count(*) FROM work.runs WHERE task_id = $1",
                        &[&task.0],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap()
    };
    // The task no to-do holds starts, so the driver has passed over the other two.
    let deadline = Instant::now() + Duration::from_secs(40);
    while runs(tasks[2]).await == 0 {
        assert!(Instant::now() < deadline, "the free task never started");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(runs(tasks[1]).await, 0);
    assert_eq!(runs(tasks[0]).await, 0);
}

#[tokio::test]
async fn a_question_asked_again_takes_a_given_due_date_and_keeps_its_own_otherwise() {
    let (_database, store) = store("goal_reask_due").await;
    let (goal, _) = goal(&store, &["Mix the paint"]).await;
    let first = chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
    let later = chrono::NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let due = async |todo: work::TodoId| -> Option<String> {
        store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT due::text FROM work.todos WHERE todo_id = $1",
                        &[&todo.0],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap()
    };
    let question = ask(&store, shade(goal, None, false)).await;
    assert_eq!(due(question).await, None);

    let given = ask(
        &store,
        NewTodo {
            due: Some(first),
            ..shade(goal, None, false)
        },
    )
    .await;
    assert_eq!(given, question);
    assert_eq!(due(question).await.as_deref(), Some("2026-12-10"));

    ask(&store, shade(goal, None, false)).await;
    assert_eq!(due(question).await.as_deref(), Some("2026-12-10"));

    ask(
        &store,
        NewTodo {
            due: Some(later),
            ..shade(goal, None, false)
        },
    )
    .await;
    assert_eq!(due(question).await.as_deref(), Some("2026-12-20"));
}
