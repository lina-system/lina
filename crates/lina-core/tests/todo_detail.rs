//! An open to-do read from `work.items` carries no `awaited` value in `detail` (lina#1567).

mod support;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, OpenedBy, TaskId, TaskKind};
use uuid::Uuid;

#[tokio::test]
async fn an_open_to_do_s_detail_carries_no_awaited_value() {
    let database = support::database("todo_detail");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");

    let alone = open_todo(&store, &agent, None, None, "Sign the lease").await;
    assert_eq!(
        detail(&store, alone).await,
        Vec::<String>::new(),
        "an open to-do's detail carried its awaited value"
    );

    let goal = open_goal(&store, &agent).await;
    let [task] = plan(&store, goal, "Book the train").await;
    let asked = open_todo(&store, &agent, Some(goal), Some(task), "Which class?").await;

    assert_eq!(
        detail(&store, asked).await,
        Vec::<String>::new(),
        "an open to-do on a task carried its awaited value"
    );
    let waiting = vec!["Which class?".to_owned()];
    assert_eq!(detail(&store, task.0).await, waiting);
    assert_eq!(detail(&store, goal.0).await, waiting);
}

async fn open_goal(store: &Store, agent: &AgentId) -> GoalId {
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
            work::goal_open(
                transaction,
                agent,
                conversation,
                "Plan the trip",
                "do it",
                None,
                None,
            )
            .await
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

async fn open_todo(
    store: &Store,
    agent: &AgentId,
    goal: Option<GoalId>,
    task: Option<TaskId>,
    what: &str,
) -> Uuid {
    let new = NewTodo {
        goal,
        task,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Person,
    };
    store
        .shared(async |transaction| work::todo_open(transaction, agent, new).await)
        .await
        .unwrap()
        .unwrap()
        .0
}

async fn detail(store: &Store, id: Uuid) -> Vec<String> {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT detail FROM work.items WHERE item_id = $1", &[&id])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}
