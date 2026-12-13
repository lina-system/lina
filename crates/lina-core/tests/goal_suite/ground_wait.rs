use std::time::{Duration, SystemTime};

use crate::common::*;
use lina_core::permissions::secrets::Entry;

const PAY: &str = "Pay the deposit by card.";
const SEND: &str = "Send the vendor the order.";
const WHY: &str = "The vendor holds the chairs for a day.";
const ORDER: &str = "Order the chairs";
const SHIP: &str = "Ship the chairs";

fn task(title: &str) -> Value {
    json!({"title": title, "purpose": title, "done_when": format!("{title}: RESULT.md names notes.md"),
        "proof": [{"kind": "file", "what": "notes.md"}], "kind": "other", "brief": format!("{title}, and upload notes.md.")})
}

fn texts(n: usize, words: &'static str) -> Vec<(&'static str, Reply)> {
    (0..n).map(|_| ("goal", text(words))).collect()
}

/// The person's message on the goal, recorded as their decision (what `plan` writes for `decided` by the person).
async fn person_said(s: &Store, goal: GoalId, words: &str) {
    let said = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
        VALUES (gen_random_uuid()::text, 'agent', 'alpha', 'agent', 'user', 'owner', $1, 'synthetic') RETURNING message_id";
    let message: i64 = sq1(s, "alpha", said, &[&words]).await;
    let decided = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, message_id)
        VALUES ($1, 'alpha', $2, 'person', $3) RETURNING decision_id";
    let _: i64 = q1(s, decided, &[&goal.0, &words, &message]).await;
}

#[tokio::test]
async fn a_call_s_tasks_wait_until_the_person_has_answered_every_tier_3_entry_of_it() {
    let (db, s) = store("ground_wait_two").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let plan = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}, {"said": SEND, "tier": 3, "why": WHY}],
        "add": [task(ORDER)]});
    let mut replies = vec![("goal", call("plan", plan))];
    replies.extend(texts(6, "The person decides the order."));
    let m = keyed(replies);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 2).await;
    let open = "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open' ORDER BY what";
    let todos: Vec<Uuid> = col1(&s, open, &[&goal.0]).await;
    assert_eq!(todos.len(), 2, "one to-do for each tier 3 entry");
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);

    answer_item(&core, todos[0], "Yes.").await;
    wait_asked(&m, "goal", 3).await;
    wait_settled(&s, conv).await;
    passes().await;
    assert!(
        runs(&s, order).await.is_empty(),
        "one answer of two leaves the task waiting"
    );
    let item = "SELECT state, detail FROM goals.items WHERE item_id = $1";
    let (state, detail): (String, Vec<String>) = row2(&s, item, &[&order.0]).await;
    assert_eq!((state.as_str(), detail.len()), ("waiting", 1));

    answer_item(&core, todos[1], "Yes.").await;
    wait_runs(&s, order, 1).await;
    assert_eq!(runs(&s, order).await[0].started_by, "plan");
}

#[tokio::test]
async fn two_plan_calls_of_one_turn_each_hold_their_own_tasks_on_their_own_to_do() {
    let (db, s) = store("ground_wait_calls").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let first = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let second = json!({"decided": [{"said": SEND, "tier": 3, "why": WHY}], "add": [task(SHIP)]});
    let mut replies = vec![
        ("goal", call("plan", first)),
        ("goal", call("plan", second)),
    ];
    replies.extend(texts(6, "The person decides the order."));
    let m = keyed(replies);
    let core = driver(&db, &m);
    // The third request carries the second call's result: both calls of the turn are saved.
    wait_asked(&m, "goal", 3).await;
    let open = "SELECT todo_id, what FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open' ORDER BY what";
    let todos: Vec<(Uuid, String)> = rows2(&s, open, &[&goal.0]).await;
    let whats: Vec<&str> = todos.iter().map(|(_, w)| w.as_str()).collect();
    assert_eq!(whats, [PAY, SEND], "each call opens its own to-do");
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let ship = TaskId(q1(&s, sql, &[&goal.0, &SHIP]).await);
    passes().await;
    assert!(runs(&s, order).await.is_empty() && runs(&s, ship).await.is_empty());

    answer_item(&core, todos[0].0, "Yes.").await;
    wait_runs(&s, order, 1).await;
    passes().await;
    assert!(
        runs(&s, ship).await.is_empty(),
        "the second call's task waits on its own to-do"
    );

    answer_item(&core, todos[1].0, "Yes.").await;
    wait_runs(&s, ship, 1).await;
}

#[tokio::test]
async fn a_lost_run_held_on_its_vault_item_goes_again_by_itself_once_the_person_names_it() {
    let (db, s) = store("ground_held_again").await;
    let mail = Entry {
        item: "mail".into(),
        field: "password".into(),
        env: "MAIL_PASSWORD".into(),
        file: false,
    };
    let task = NewTask {
        secrets: vec![mail],
        ..new_task("Sign in", other())
    };
    let (goal, _, tasks) =
        open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[task]).await;
    let task = tasks[0];
    person_said(&s, goal, "Sign in with the mail account.").await;
    let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
    let new = NewRun {
        brief: "Sign in, and upload notes.md.",
        started_by: StartedBy::Plan,
        tool: Some("claude"),
    };
    let first = shared(&s, async |tx| goals::run_queue(tx, task, new).await)
        .await
        .expect("the person's words name the item");
    let tools = ["claude".to_owned()];
    let lease = Duration::from_secs(90);
    let claimed = shared(&s, async |tx| {
        goals::run_claim(tx, machine, &tools, &[], lease).await
    })
    .await
    .expect("the queued run is claimed");
    assert_eq!(claimed.run, first);

    // The person takes the item back while the run is out, and then its node falls silent.
    person_said(&s, goal, "Don't use the mail account.").await;
    let later = SystemTime::now() + Duration::from_secs(3600);
    let hold = Duration::from_secs(1);
    shared(&s, async |tx| {
        goals::runs_recover_quiet(tx, later, hold).await
    })
    .await;
    let lost: Vec<(String, String)> = runs(&s, task)
        .await
        .into_iter()
        .map(|r| (r.state, r.cause))
        .collect();
    assert_eq!(
        lost,
        [("cancelled".to_owned(), "lost".to_owned())],
        "no run replaces it while the latest words refuse the item"
    );

    let m = keyed(texts(8, "Asked the person about the mail account."));
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    passes().await;
    assert_eq!(runs(&s, task).await.len(), 1, "the refusal still holds it");

    person_said(&s, goal, "Use the mail account again.").await;
    wait_runs(&s, task, 2).await;
    let next = &runs(&s, task).await[1];
    assert_eq!(
        (next.state.as_str(), next.started_by.as_str()),
        ("queued", "rule")
    );
}
