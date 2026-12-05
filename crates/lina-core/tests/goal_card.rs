//! A stuck goal whose agent wrote no line carries none of the core's English lines in what `work.items`
//! gives the app to show (lina#1611). `work.goal_stand` keeps those lines: they are what the agent is told.

mod support;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, OpenedBy, TaskId, TaskKind};
use serde_json::{Value, json};
use uuid::Uuid;

const EXACT: &[&str] = &["plan", "decide what is next"];
const PREFIX: &[&str] = &[
    "verify: ",
    "to start: ",
    "run on ",
    "running: ",
    "queued: ",
    "checks: ",
];

#[tokio::test]
async fn a_stuck_goal_with_no_line_shows_none_of_the_core_s_lines() {
    let database = support::database("goal_card");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");

    let unplanned = open_goal(&store, &agent, "Name the cafe").await;
    stick(&store, unplanned).await;
    assert_eq!(stand(&store, unplanned).await, vec!["plan".to_owned()]);
    shows_no_core_line(&store, unplanned).await;
    assert_eq!(waits(&store, unplanned).await, json!([]));

    let goal = open_goal(&store, &agent, "Find chair vendors").await;
    let [task] = plan(&store, goal, "Collect vendors").await;
    drop_task(&store, goal, task).await;
    stick(&store, goal).await;
    assert_eq!(
        stand(&store, goal).await,
        vec!["decide what is next".to_owned()]
    );
    shows_no_core_line(&store, goal).await;
    assert_eq!(waits(&store, goal).await, json!([]));

    let ready = open_goal(&store, &agent, "Book the trip").await;
    plan(&store, ready, "Book the train").await;
    assert_eq!(
        waits(&store, ready).await,
        json!([{"kind": "to_start", "task": "Book the train"}])
    );

    let asked = open_goal(&store, &agent, "Pick a day").await;
    open_todo(&store, &agent, asked, "Which day suits you?").await;
    assert_eq!(
        waits(&store, asked).await,
        json!([{"kind": "todo", "todo": "Which day suits you?"}])
    );
}

fn core_line(line: &str) -> bool {
    EXACT.contains(&line) || PREFIX.iter().any(|words| line.starts_with(words))
}

async fn shows_no_core_line(store: &Store, goal: GoalId) {
    let (state, line, detail) = shown(store, goal).await;
    assert_eq!(state, "stuck", "{detail:?}");
    assert!(line.is_empty(), "{line}");
    assert!(
        detail.iter().all(|line| !core_line(line)),
        "the item shows a core line: {detail:?}"
    );
}

async fn open_goal(store: &Store, agent: &AgentId, title: &str) -> GoalId {
    let conversation: Uuid = store
        .scoped(agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            work::goal_open(transaction, agent, conversation, title, "do it", None, None).await
        })
        .await
        .unwrap()
}

async fn plan(store: &Store, goal: GoalId, title: &str) -> [TaskId; 1] {
    let task = NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title} is done"),
        kind: TaskKind::Other { doer: None },
        brief: format!("do {title}"),
        skills: Vec::new(),
        tool: None,
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    };
    store
        .shared(async |transaction| work::plan_change(transaction, goal, &[task], &[]).await)
        .await
        .unwrap()
        .try_into()
        .unwrap()
}

async fn drop_task(store: &Store, goal: GoalId, task: TaskId) {
    let dropped = store
        .shared(async |transaction| {
            work::plan_change(transaction, goal, &[], &[(task, "not needed")]).await
        })
        .await
        .unwrap();
    assert!(dropped.is_empty());
}

async fn stick(store: &Store, goal: GoalId) {
    let tries = 3_i32;
    store
        .shared(async |transaction| {
            Ok(transaction
                .execute(
                    "UPDATE work.goals SET wake_tries = $2 WHERE goal_id = $1",
                    &[&goal.0, &tries],
                )
                .await?)
        })
        .await
        .unwrap();
}

async fn shown(store: &Store, goal: GoalId) -> (String, String, Vec<String>) {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT state, line, detail FROM work.items WHERE item_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await
        .unwrap()
}

async fn open_todo(store: &Store, agent: &AgentId, goal: GoalId, what: &str) {
    let new = NewTodo {
        goal: Some(goal),
        task: None,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    store
        .shared(async |transaction| work::todo_open(transaction, agent, new).await)
        .await
        .unwrap()
        .unwrap();
}

async fn waits(store: &Store, goal: GoalId) -> Value {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT waits FROM work.items WHERE item_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn stand(store: &Store, goal: GoalId) -> Vec<String> {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT detail FROM work.goal_stand WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}
