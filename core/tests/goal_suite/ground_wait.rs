use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use crate::common::*;
use lina_core::permissions::secrets::Entry;

const PAY: &str = "Pay the deposit by card.";
const SEND: &str = "Send the vendor the order.";
const WHY: &str = "The vendor holds the chairs for a day.";
const ORDER: &str = "Order the chairs";
const SHIP: &str = "Ship the chairs";
const REFUSED: &str = "The person said no to the deposit.";
const ASK: &str = "Buy the chairs from the vendor.";
const AGAIN: &str = "Please try that once more.";

fn task(title: &str) -> Value {
    json!({"title": title, "purpose": title, "done_when": format!("{title}: RESULT.md names notes.md"),
        "proof": [{"kind": "file", "what": "notes.md"}], "kind": "other", "brief": format!("{title}, and upload notes.md.")})
}

fn texts(n: usize, words: &'static str) -> Vec<(&'static str, Reply)> {
    (0..n).map(|_| ("goal", text(words))).collect()
}

/// The message that opened the request's turn, which every request of the turn ends its user messages with.
fn opened(req: &Request) -> String {
    messages(req)
        .into_iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| content(&m))
        .unwrap_or_default()
}

/// The goal session's requests keyed by the person's message that opened the turn (`[LINA app]`): a turn of the
/// core's own reads "goal".
fn by_words(req: &Request) -> &'static str {
    let last = opened(req);
    let person = last.contains("[LINA app]");
    match session(req) {
        "goal" if person && last.contains(AGAIN) => "again",
        "goal" if person && last.contains(ASK) => "ask",
        other => other,
    }
}

/// As by_words, with the core's turn that handles an answer read "answer".
fn by_words_or_answer(req: &Request) -> &'static str {
    match session(req) {
        "goal" if opened(req).contains("Why you are woken: a to-do of this goal was answered") => {
            "answer"
        }
        _ => by_words(req),
    }
}

/// The goal session's requests keyed by why the core woke it: the turn that handles an answer reads "answer", and
/// the goal handed to beta "beta".
fn by_wake(req: &Request) -> &'static str {
    if content(&req.body["messages"][0]).contains("You are beta, a LINA agent.") {
        return "beta";
    }
    let last = opened(req);
    match session(req) {
        "goal" if last.contains("Why you are woken: a to-do of this goal was answered") => "answer",
        other => other,
    }
}

/// The person's words on the goal, with the client's id and the id of the message they try again.
/// `after_this` waits for a goal wake that is already running. Steering the words into that wake
/// can drain the engine's queue while its prompt is still starting, and the prompt then fails
/// because the agent is busy.
async fn say(core: &Core, goal: GoalId, words: &str, id: Uuid, retry_of: Option<Uuid>) {
    let mut body =
        json!({"parts": [{"type": "text", "text": words}], "id": id, "after_this": true});
    if let Some(earlier) = retry_of {
        body["retry_of"] = json!(earlier);
    }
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

// The driver's passes go on while the turn that handles the person's answer is queued or running, so the answer alone
// does not let the call's tasks start: they wait until that turn ends, which drops them here.
#[tokio::test]
async fn a_refused_entry_keeps_its_tasks_and_handed_goal_waiting_until_the_session_handles_the_answer()
 {
    let (db, s) = store_agents("ground_wait_refused", &["alpha", "beta"]).await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let mut handed = task(SHIP);
    handed["agent"] = json!("beta");
    let plan =
        json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER), handed]});
    let drop = json!({"drop": [{"task": 1, "why": REFUSED}, {"task": 2, "why": REFUSED}]});
    let (dropping, gate) = held("plan", drop);
    let mut replies = vec![
        ("goal", call("plan", plan)),
        ("answer", dropping),
        ("answer", text("Both tasks are dropped.")),
    ];
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let ship: Uuid = q1(&s, sql, &[&goal.0, &SHIP]).await;
    let beta_turns = "SELECT count(*) FROM talk.turns t JOIN goals.goals g USING (conversation_id) WHERE g.task_id = $1";

    answer_item(&core, todo, "No, drop it.").await;
    // The turn that handles the answer is held open here while the passes go on.
    answer_turn(&m, 1).await;
    passes().await;
    assert!(
        runs(&s, order).await.is_empty(),
        "the answer turn has not ended"
    );
    assert_eq!(
        q1::<i64>(&s, beta_turns, &[&ship]).await,
        0,
        "the goal handed to beta is not driven"
    );

    gate.send(()).unwrap();
    wait_settled(&s, conv).await;
    passes().await;
    assert!(runs(&s, order).await.is_empty(), "the session dropped it");
    let state = "SELECT state FROM goals.tasks WHERE task_id = $1";
    assert_eq!(q1::<String>(&s, state, &[&order.0]).await, "dropped");
}

// A turn that retries an instruction keeps the entry an earlier attempt saved and opens no second to-do for it; the
// task it adds waits on the earlier attempt's to-do.
#[tokio::test]
async fn a_retry_that_repeats_a_saved_entry_holds_its_new_task_on_the_entry_s_open_to_do() {
    let (db, s) = store("ground_wait_retry").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let first = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let again = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER), task(SHIP)]});
    // The asking turn has no reply after its plan call, so it fails past the change.
    let mut replies = vec![
        ("ask", call("plan", first)),
        ("again", call("plan", again)),
        ("again", text("The person decides the deposit.")),
    ];
    replies.extend(texts(8, "The person decides the deposit."));
    let m = Magpie::keyed(by_words, replies);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;
    let asked = Uuid::new_v4();
    say(&core, goal, ASK, asked, None).await;
    wait_settled(&s, conv).await;
    say(&core, goal, AGAIN, Uuid::new_v4(), Some(asked)).await;
    wait_settled(&s, conv).await;

    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND what = $2 AND state = 'open'";
    let todos: Vec<Uuid> = col1(&s, open, &[&goal.0, &PAY]).await;
    assert_eq!(todos.len(), 1, "the repeated entry opens no second to-do");
    let decided = "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND sentence = $2";
    assert_eq!(q1::<i64>(&s, decided, &[&goal.0, &PAY]).await, 1);
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let ship = TaskId(q1(&s, sql, &[&goal.0, &SHIP]).await);
    passes().await;
    assert!(runs(&s, order).await.is_empty());
    assert!(
        runs(&s, ship).await.is_empty(),
        "the retry's new task waits on the earlier to-do"
    );

    answer_item(&core, todos[0], "Yes.").await;
    wait_runs(&s, ship, 1).await;
    wait_runs(&s, order, 1).await;
}

// The person answers an earlier attempt's to-do while the retry runs, before it repeats the entry: the retry's new task
// still waits on that to-do, through the turn that handles the answer, which drops it.
#[tokio::test]
async fn a_retry_that_repeats_an_entry_answered_during_it_holds_its_new_task_until_the_answer_is_handled()
 {
    let (db, s) = store("ground_wait_retry_answered").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let first = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let again = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER), task(SHIP)]});
    // Bytes are on the wire and the call is not finished, so plan has not run. A hold before the
    // first byte lets the request time out, and the engine prompts again while that call is open.
    let (retry_gate, retry_hold) = mpsc::channel();
    let repeating = Reply::PausedCall(
        "retry-plan".into(),
        "plan".into(),
        again.to_string(),
        retry_hold,
    );
    let drop = json!({"drop": [{"task": 1, "why": REFUSED}, {"task": 2, "why": REFUSED}]});
    let (dropping, answer_gate) = held("plan", drop);
    let mut replies = vec![
        ("ask", call("plan", first)),
        ("ask", text("The person decides the deposit.")),
        ("again", repeating),
        ("again", text("The person decides the deposit.")),
        ("answer", dropping),
    ];
    replies.extend((0..3).map(|_| ("answer", text("Both tasks are dropped."))));
    replies.extend(texts(8, "The person decides the deposit."));
    let m = Magpie::keyed(by_words_or_answer, replies);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;
    let asked = Uuid::new_v4();
    say(&core, goal, ASK, asked, None).await;
    wait_settled(&s, conv).await;
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND what = $2 AND state = 'open'";
    let todo: Uuid = q1(&s, open, &[&goal.0, &PAY]).await;

    // The retry runs, held before its plan call, while the person answers.
    let url = format!("{}/goals/items/{}/talk", api(&core), goal.0);
    let body = json!({"parts": [{"type": "text", "text": AGAIN}], "id": Uuid::new_v4(), "retry_of": asked});
    let retry = tokio::spawn(async move {
        let r = http()
            .post(url)
            .header("x-lina-token", TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    });
    until("the retry did not start", async || {
        m.requests().iter().any(|r| by_words(r) == "again")
    })
    .await;
    answer_item(&core, todo, "No, drop it.").await;
    retry_gate.send(()).unwrap();
    let (status, stream) = retry.await.unwrap();
    assert_eq!(status, 200, "{stream}");
    // The answer turn is still held, so the conversation is not settled. Wait for the retry's task only.
    let saved = "SELECT count(*) FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    until("the retry saved no task", async || {
        q1::<i64>(&s, saved, &[&goal.0, &SHIP]).await == 1
    })
    .await;

    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let ship = TaskId(q1(&s, sql, &[&goal.0, &SHIP]).await);
    let holds = "SELECT $2 = ANY(held_by) FROM goals.tasks WHERE task_id = $1";
    assert!(
        q1::<bool>(&s, holds, &[&ship.0, &todo]).await,
        "the retry's new task waits on the answered to-do"
    );
    until("the answer woke no turn", async || {
        m.requests()
            .iter()
            .any(|r| by_words_or_answer(r) == "answer")
    })
    .await;
    passes().await;
    assert!(runs(&s, order).await.is_empty());
    assert!(
        runs(&s, ship).await.is_empty(),
        "the answer turn has not ended"
    );

    answer_gate.send(()).unwrap();
    wait_settled(&s, conv).await;
    passes().await;
    assert!(runs(&s, order).await.is_empty() && runs(&s, ship).await.is_empty());
    let state = "SELECT state FROM goals.tasks WHERE task_id = $1";
    assert_eq!(q1::<String>(&s, state, &[&ship.0]).await, "dropped");
    assert_eq!(q1::<String>(&s, state, &[&order.0]).await, "dropped");
}

/// A goal whose task waits on one tier 3 to-do: the person answered it, the run that started is out on a node, and they
/// reopened the to-do. `later` are the replies of the turns that handle their next answer.
struct Reopen {
    _db: Database,
    s: Store,
    conv: Uuid,
    core: Core,
    m: Magpie,
    todo: Uuid,
    order: TaskId,
}

async fn reopened(name: &str, later: Vec<(&'static str, Reply)>) -> Reopen {
    let (db, s) = store(name).await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let (machine, _) = join_machine(&s, "m1", &["lina-engine"], &[]).await;
    let plan = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let mut replies = vec![
        ("goal", call("plan", plan)),
        ("answer", text("The order goes ahead.")),
    ];
    replies.extend(later);
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);

    answer_item(&core, todo, "Yes.").await;
    wait_runs(&s, order, 1).await;
    let first = runs(&s, order).await[0].id;
    let tools = ["lina-engine".to_owned()];
    let lease = Duration::from_secs(90);
    let claimed = shared(&s, async |tx| {
        goals::run_claim(tx, machine, &tools, &[], lease).await
    })
    .await
    .expect("the queued run is claimed");
    assert_eq!(claimed.run, first);
    let back = shared(&s, async |tx| goals::todo_reopen(tx, TodoId(todo)).await).await;
    assert_eq!(back, goals::Reopened::Open);
    Reopen {
        _db: db,
        s,
        conv,
        core,
        m,
        todo,
        order,
    }
}

/// The run's node falls silent: the run is lost, and its replacement is queued unless the task waits.
async fn lose(s: &Store) {
    let later = SystemTime::now() + Duration::from_secs(3600);
    let hold = Duration::from_secs(1);
    shared(s, async |tx| {
        goals::runs_recover_quiet(tx, later, hold).await
    })
    .await;
}

/// The worker's lease expired while its node kept polling. `run_take` marks the run rejected with cause `lost`, and
/// the open `held_by` to-do refuses the replacement.
async fn lose_polling(s: &Store, task: TaskId) {
    let node = MachineId(
        q1(
            s,
            "SELECT node_id FROM goals.runs WHERE task_id = $1 AND state = 'running'",
            &[&task.0],
        )
        .await,
    );
    exec(
        s,
        "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE task_id = $1 AND state = 'running'",
        &[&task.0],
    )
    .await;
    let tools = ["lina-engine".to_owned()];
    let facts: Facts = serde_json::from_value(json!({
        "os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128_000, "slots": 1,
        "steady": true, "fast_link": true, "unconfined": []
    }))
    .unwrap();
    let hold = Duration::from_secs(60);
    let lease = Duration::from_secs(90);
    let taken = shared(s, async |tx| {
        nodes::machine_seen(tx, node, &tools, &facts).await?;
        goals::run_take(tx, node, &tools, &[], hold, lease).await
    })
    .await;
    assert!(
        taken.is_none(),
        "the reopened to-do refuses the replacement"
    );
}

async fn states(s: &Store, task: TaskId) -> Vec<(String, String)> {
    runs(s, task)
        .await
        .into_iter()
        .map(|r| (r.state, r.cause))
        .collect()
}

fn lost_only() -> Vec<(String, String)> {
    vec![("cancelled".to_owned(), "lost".to_owned())]
}

fn rejected_lost() -> Vec<(String, String)> {
    vec![("rejected".to_owned(), "lost".to_owned())]
}

/// Waits until the core has woken the session for the person's `n`th answer; its turn is held open by a gated reply.
async fn answer_turn(m: &Magpie, n: usize) {
    until("the answer woke no turn", async || {
        m.requests()
            .iter()
            .filter(|r| by_wake(r) == "answer")
            .count()
            >= n
    })
    .await;
}

// A run lost while the to-do is reopened gets no replacement; it goes by itself once the person answers again and
// the turn that handles the answer has ended.
#[tokio::test]
async fn a_lost_run_waiting_on_a_reopened_to_do_goes_again_once_the_answer_is_handled() {
    let (handling, gate) = held("plan", json!({"line": "The person said yes again."}));
    let mut later = vec![("answer", handling)];
    later.extend((0..3).map(|_| ("answer", text("The order goes ahead again."))));
    let r = reopened("ground_wait_reopened", later).await;
    lose(&r.s).await;
    passes().await;
    assert_eq!(
        states(&r.s, r.order).await,
        lost_only(),
        "no run replaces it while the to-do is open"
    );

    answer_item(&r.core, r.todo, "Yes, go on.").await;
    answer_turn(&r.m, 2).await;
    passes().await;
    assert_eq!(
        runs(&r.s, r.order).await.len(),
        1,
        "the answer turn has not ended"
    );

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    wait_runs(&r.s, r.order, 2).await;
    let next = &runs(&r.s, r.order).await[1];
    assert_eq!(
        (next.state.as_str(), next.started_by.as_str()),
        ("queued", "rule")
    );
}

// The worker's lease expires while its node keeps polling, and the to-do is open again: `run_take` leaves the run
// rejected with cause `lost` and queues no replacement. Once the person answers and that turn ends, the task goes
// by itself.
#[tokio::test]
async fn a_rejected_lost_run_on_a_reopened_to_do_goes_again_once_the_answer_is_handled() {
    let (handling, gate) = held("plan", json!({"line": "The person said yes again."}));
    let mut later = vec![("answer", handling)];
    later.extend((0..3).map(|_| ("answer", text("The order goes ahead again."))));
    let r = reopened("ground_wait_rejected_lost", later).await;
    lose_polling(&r.s, r.order).await;
    passes().await;
    assert_eq!(
        states(&r.s, r.order).await,
        rejected_lost(),
        "no run replaces a rejected lost run while the to-do is open"
    );

    answer_item(&r.core, r.todo, "Yes, go on.").await;
    answer_turn(&r.m, 2).await;
    passes().await;
    assert_eq!(
        runs(&r.s, r.order).await.len(),
        1,
        "the answer turn has not ended"
    );

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    wait_runs(&r.s, r.order, 2).await;
    let next = &runs(&r.s, r.order).await[1];
    assert_eq!(
        (next.state.as_str(), next.started_by.as_str()),
        ("queued", "rule")
    );
}

// The person refuses the reopened to-do, and the run's node falls silent before the turn that handles the refusal has
// ended: no run replaces the lost one then, and none after the turn drops the task.
#[tokio::test]
async fn a_refusal_before_a_lost_run_is_recovered_leaves_the_task_without_a_new_run() {
    let drop = json!({"drop": [{"task": 1, "why": REFUSED}]});
    let (dropping, gate) = held("plan", drop);
    let mut later = vec![("answer", dropping)];
    later.extend((0..3).map(|_| ("answer", text("The order is dropped."))));
    let r = reopened("ground_wait_refused_lost", later).await;
    answer_item(&r.core, r.todo, "No, drop it.").await;
    answer_turn(&r.m, 2).await;
    lose(&r.s).await;
    assert_eq!(
        states(&r.s, r.order).await,
        lost_only(),
        "recovery queues no replacement before the refusal is handled"
    );
    passes().await;
    assert_eq!(states(&r.s, r.order).await, lost_only());

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    passes().await;
    assert_eq!(
        states(&r.s, r.order).await,
        lost_only(),
        "the dropped task does not go again"
    );
    let state = "SELECT state FROM goals.tasks WHERE task_id = $1";
    assert_eq!(q1::<String>(&r.s, state, &[&r.order.0]).await, "dropped");
}

// The person answers the reopened to-do again, and the run's node falls silent while the turn that handles that answer
// runs: the lost run waits for that turn, then goes by itself.
#[tokio::test]
async fn a_run_lost_while_the_second_answer_is_handled_goes_again_once_that_turn_ends() {
    let (handling, gate) = held("plan", json!({"line": "The person said yes again."}));
    let mut later = vec![("answer", handling)];
    later.extend((0..3).map(|_| ("answer", text("The order goes ahead again."))));
    let r = reopened("ground_wait_lost_in_turn", later).await;
    answer_item(&r.core, r.todo, "Yes, continue.").await;
    answer_turn(&r.m, 2).await;
    lose(&r.s).await;
    assert_eq!(
        states(&r.s, r.order).await,
        lost_only(),
        "recovery queues no replacement before the answer is handled"
    );
    passes().await;
    assert_eq!(states(&r.s, r.order).await, lost_only());

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    wait_runs(&r.s, r.order, 2).await;
    let next = &runs(&r.s, r.order).await[1];
    assert_eq!(
        (next.state.as_str(), next.started_by.as_str()),
        ("queued", "rule")
    );
}

// The run is already queued when the person reopens its to-do. The second answer closes that to-do while the turn
// that handles it is still going, and the queued run stays unclaimed. The turn then drops the task, so the run never
// starts.
#[tokio::test]
async fn a_queued_run_on_a_reopened_to_do_stays_unclaimed_until_the_answer_is_handled() {
    let (db, s) = store("ground_wait_reopen_claim").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let (machine, _) = join_machine(&s, "m1", &["lina-engine"], &[]).await;
    let plan = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let drop = json!({"drop": [{"task": 1, "why": REFUSED}]});
    let (dropping, gate) = held("plan", drop);
    let mut replies = vec![
        ("goal", call("plan", plan)),
        ("answer", text("The order goes ahead.")),
        ("answer", dropping),
    ];
    replies.extend((0..3).map(|_| ("answer", text("The order is dropped."))));
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);

    answer_item(&core, todo, "Yes.").await;
    wait_runs(&s, order, 1).await;
    assert_eq!(runs(&s, order).await[0].state, "queued");
    let back = shared(&s, async |tx| goals::todo_reopen(tx, TodoId(todo)).await).await;
    assert_eq!(back, goals::Reopened::Open);

    answer_item(&core, todo, "No, drop it.").await;
    answer_turn(&m, 2).await;
    passes().await;
    let todo_state = "SELECT state FROM goals.todos WHERE todo_id = $1";
    assert_eq!(q1::<String>(&s, todo_state, &[&todo]).await, "done");
    let tools = ["lina-engine".to_owned()];
    let lease = Duration::from_secs(90);
    let claimed = shared(&s, async |tx| {
        goals::run_claim(tx, machine, &tools, &[], lease).await
    })
    .await;
    assert!(claimed.is_none(), "the answer turn has not ended");
    assert_eq!(runs(&s, order).await[0].state, "queued");

    gate.send(()).unwrap();
    wait_settled(&s, conv).await;
    passes().await;
    assert_eq!(runs(&s, order).await[0].state, "cancelled");
    let again = shared(&s, async |tx| {
        goals::run_claim(tx, machine, &tools, &[], lease).await
    })
    .await;
    assert!(again.is_none(), "the dropped task does not run");
    let state = "SELECT state FROM goals.tasks WHERE task_id = $1";
    assert_eq!(q1::<String>(&s, state, &[&order.0]).await, "dropped");
}

// Every path that queues a run asks the same question: a run queued directly also waits for the turn that handles
// the person's answer.
#[tokio::test]
async fn a_run_queued_directly_waits_until_the_turn_that_handles_the_answer_has_ended() {
    let (db, s) = store("ground_wait_direct").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let plan = json!({"decided": [{"said": PAY, "tier": 3, "why": WHY}], "add": [task(ORDER)]});
    let (handling, gate) = held("plan", json!({"line": "The person said yes."}));
    let mut replies = vec![("goal", call("plan", plan)), ("answer", handling)];
    replies.extend((0..3).map(|_| ("answer", text("The order goes ahead."))));
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);

    answer_item(&core, todo, "Yes.").await;
    answer_turn(&m, 1).await;
    let new = NewRun {
        brief: "Order the chairs, and upload notes.md.",
        started_by: StartedBy::Plan,
        tool: None,
    };
    let direct = shared(&s, async |tx| goals::run_queue(tx, order, new).await).await;
    assert!(direct.is_none(), "the answer turn has not ended");
    passes().await;
    assert!(runs(&s, order).await.is_empty());

    gate.send(()).unwrap();
    wait_runs(&s, order, 1).await;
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

struct ChatHold {
    _db: Database,
    s: Store,
    conv: Uuid,
    _core: Core,
    m: Magpie,
    order: TaskId,
}

async fn chat_closed(name: &str, said: &str, answer: Reply) -> ChatHold {
    let (db, s) = store(name).await;
    let (goal, conv, tasks) = open_goal(
        &s,
        "alpha",
        "Order chairs",
        "Order the chairs.",
        &[new_task(ORDER, other())],
    )
    .await;
    let order = tasks[0];
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            why: WHY,
            judgement: true,
            ..new_todo(Some(goal), PAY)
        },
    )
    .await;
    shared(&s, async |tx| {
        goals::tasks_hold(tx, &[order], &[todo]).await
    })
    .await;
    let mut replies = vec![
        ("app", close_todo(todo.0, said, "this_turn")),
        ("app", text("The person answered in the chat.")),
        ("answer", answer),
    ];
    replies.extend((0..3).map(|_| ("answer", text("The answer is handled."))));
    replies.extend(texts(8, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    wait_settled(&s, conv).await;
    assert!(
        runs(&s, order).await.is_empty(),
        "the task waits before the chat"
    );
    talk(&core, said).await;
    until("the chat did not close the to-do", async || {
        q1::<String>(
            &s,
            "SELECT state FROM goals.todos WHERE todo_id = $1",
            &[&todo.0],
        )
        .await
            == "done"
    })
    .await;
    ChatHold {
        _db: db,
        s,
        conv,
        _core: core,
        m,
        order,
    }
}

#[tokio::test]
async fn a_chat_close_holds_the_task_until_the_answer_turn_drops_it() {
    let drop = json!({"drop": [{"task": 1, "why": REFUSED}]});
    let (dropping, gate) = held("plan", drop);
    let r = chat_closed("ground_wait_chat_drop", REFUSED, dropping).await;
    answer_turn(&r.m, 1).await;
    passes().await;
    assert!(
        runs(&r.s, r.order).await.is_empty(),
        "the answer turn has not ended"
    );

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    passes().await;
    assert!(
        runs(&r.s, r.order).await.is_empty(),
        "the dropped task does not run"
    );
    let state = "SELECT state FROM goals.tasks WHERE task_id = $1";
    assert_eq!(q1::<String>(&r.s, state, &[&r.order.0]).await, "dropped");
}

#[tokio::test]
async fn a_chat_close_holds_the_task_until_the_answer_turn_ends() {
    let (handling, gate) = held("plan", json!({"line": "The order goes ahead."}));
    let r = chat_closed("ground_wait_chat_go", "Yes, go on.", handling).await;
    answer_turn(&r.m, 1).await;
    passes().await;
    assert!(
        runs(&r.s, r.order).await.is_empty(),
        "the answer turn has not ended"
    );

    gate.send(()).unwrap();
    wait_settled(&r.s, r.conv).await;
    wait_runs(&r.s, r.order, 1).await;
    let next = &runs(&r.s, r.order).await[0];
    assert_eq!(
        (next.state.as_str(), next.started_by.as_str()),
        ("queued", "plan")
    );
}

fn task_waits(title: &str, waits_on: Value) -> Value {
    let mut t = task(title);
    t["waits_on"] = waits_on;
    t
}

fn by_words_answer_or_beta(req: &Request) -> &'static str {
    if content(&req.body["messages"][0]).contains("You are beta, a LINA agent.") {
        return "beta";
    }
    by_words_or_answer(req)
}

#[tokio::test]
async fn a_plan_call_holds_only_dependent_and_unclear_tasks_while_independent_runs() {
    let (db, s) = store("ground_wait_selective").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let dep = task_waits(ORDER, json!([PAY]));
    let indep = task_waits("Measure the room", json!([]));
    let unclear = task("Check the doorway");
    let plan = json!({
        "decided": [{"said": PAY, "tier": 3, "why": WHY}],
        "add": [dep, indep, unclear],
    });
    let (handling, gate) = held("plan", json!({"line": "The person said yes."}));
    let mut replies = vec![("goal", call("plan", plan)), ("answer", handling)];
    replies.extend((0..3).map(|_| ("answer", text("The order goes ahead."))));
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let measure = TaskId(q1(&s, sql, &[&goal.0, &"Measure the room"]).await);
    let doorway = TaskId(q1(&s, sql, &[&goal.0, &"Check the doorway"]).await);

    wait_runs(&s, measure, 1).await;
    passes().await;
    assert!(
        runs(&s, order).await.is_empty(),
        "the dependent task waits on the judgement"
    );
    assert!(
        runs(&s, doorway).await.is_empty(),
        "the task with unclear dependency keeps waiting"
    );
    let item = "SELECT state, detail FROM goals.items WHERE item_id = $1";
    for waited in [order, doorway] {
        let (state, detail): (String, Vec<String>) = row2(&s, item, &[&waited.0]).await;
        assert_eq!(
            (state.as_str(), detail.as_slice()),
            ("waiting", [PAY.to_owned()].as_slice())
        );
    }

    answer_item(&core, todo, "Yes.").await;
    answer_turn(&m, 1).await;
    passes().await;
    assert!(
        runs(&s, order).await.is_empty() && runs(&s, doorway).await.is_empty(),
        "dependent and unclear tasks wait until the answer turn ends"
    );

    gate.send(()).unwrap();
    wait_runs(&s, order, 1).await;
    wait_runs(&s, doorway, 1).await;
}

async fn assert_holds_after_plans(name: &str, plans: Vec<Value>) {
    let (db, s) = store(name).await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let (handling, gate) = held("plan", json!({"line": "The person said yes."}));
    let mut replies: Vec<(&'static str, Reply)> = plans
        .into_iter()
        .map(|p| ("goal", call("plan", p)))
        .collect();
    replies.push(("answer", handling));
    replies.extend((0..3).map(|_| ("answer", text("The order goes ahead."))));
    replies.extend(texts(6, "The person decides the deposit."));
    let m = Magpie::keyed(by_wake, replies);
    let core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let measure = TaskId(q1(&s, sql, &[&goal.0, &"Measure the room"]).await);

    wait_runs(&s, measure, 1).await;
    passes().await;
    assert!(runs(&s, order).await.is_empty(), "{name}: dependent waits");

    answer_item(&core, todo, "Yes.").await;
    answer_turn(&m, 1).await;
    passes().await;
    assert!(
        runs(&s, order).await.is_empty(),
        "{name}: dependent waits through the answer turn"
    );

    gate.send(()).unwrap();
    wait_runs(&s, order, 1).await;
}

#[tokio::test]
async fn reordering_or_splitting_a_plan_call_keeps_the_same_holds() {
    let dep = || task_waits(ORDER, json!([PAY]));
    let indep = || task_waits("Measure the room", json!([]));
    let pay = || json!([{"said": PAY, "tier": 3, "why": WHY}]);
    assert_holds_after_plans(
        "ground_wait_reordered",
        vec![json!({"decided": pay(), "add": [indep(), dep()]})],
    )
    .await;
    assert_holds_after_plans(
        "ground_wait_split_dep_first",
        vec![
            json!({"decided": pay(), "add": [dep()]}),
            json!({"add": [indep()]}),
        ],
    )
    .await;
    assert_holds_after_plans(
        "ground_wait_split_decided_first",
        vec![json!({"decided": pay()}), json!({"add": [dep(), indep()]})],
    )
    .await;
    assert_holds_after_plans(
        "ground_wait_split_indep_first",
        vec![
            json!({"add": [indep()]}),
            json!({"decided": pay(), "add": [dep()]}),
        ],
    )
    .await;

    // A later turn can also name an earlier judgement by its todo_id UUID.
    let (db, s) = store("ground_wait_by_uuid").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let first = json!({"decided": pay()});
    let mut replies = vec![("goal", call("plan", first))];
    replies.extend(texts(6, "The person decides the deposit."));
    let m = keyed(replies);
    let core1 = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await;
    wait_settled(&s, conv).await;
    drop(core1);
    let (handling, gate) = held("plan", json!({"line": "The person said yes."}));
    let mut replies2 = vec![
        (
            "ask",
            call(
                "plan",
                json!({"add": [task_waits(ORDER, json!([todo.to_string()])), indep()]}),
            ),
        ),
        ("ask", text("Added both tasks.")),
        ("answer", handling),
    ];
    replies2.extend((0..3).map(|_| ("answer", text("The order goes ahead."))));
    replies2.extend(texts(4, "Waiting."));
    let m2 = Magpie::keyed(by_words_or_answer, replies2);
    let core2 = driver(&db, &m2);
    say(&core2, goal, ASK, Uuid::new_v4(), None).await;
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let measure = TaskId(q1(&s, sql, &[&goal.0, &"Measure the room"]).await);
    wait_runs(&s, measure, 1).await;
    passes().await;
    assert!(runs(&s, order).await.is_empty());
    answer_item(&core2, todo, "Yes.").await;
    answer_turn(&m2, 1).await;
    passes().await;
    assert!(runs(&s, order).await.is_empty());
    gate.send(()).unwrap();
    wait_runs(&s, order, 1).await;
}

#[tokio::test]
async fn retries_and_handoffs_keep_independent_running_and_dependent_waiting() {
    let (db, s) = store_agents("ground_wait_retry_handoff", &["alpha", "beta"]).await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let mut handed_dep = task_waits(SHIP, json!([PAY]));
    handed_dep["agent"] = json!("beta");
    let mut handed_indep = task_waits("Check fabric stock", json!([]));
    handed_indep["agent"] = json!("beta");
    let indep1 = task_waits("Measure the room", json!([]));
    let dep2 = task_waits(ORDER, json!([PAY]));
    let first = json!({
        "decided": [{"said": PAY, "tier": 3, "why": WHY}],
        "add": [handed_dep.clone(), indep1.clone()],
    });
    let again = json!({
        "decided": [{"said": PAY, "tier": 3, "why": WHY}],
        "add": [handed_dep, indep1, dep2, handed_indep],
    });
    let (retry_gate, retry_hold) = mpsc::channel();
    let repeating = Reply::PausedCall(
        "retry-plan".into(),
        "plan".into(),
        again.to_string(),
        retry_hold,
    );
    let (handling, answer_gate) = held("plan", json!({"line": "The person said yes."}));
    let mut replies = vec![
        ("ask", call("plan", first)),
        ("ask", text("The person decides the deposit.")),
        ("again", repeating),
        ("again", text("The person decides the deposit.")),
        ("answer", handling),
    ];
    replies.extend((0..3).map(|_| ("answer", text("The order goes ahead."))));
    replies.extend((0..8).map(|_| ("beta", text("Beta working."))));
    replies.extend(texts(8, "The person decides the deposit."));
    let m = Magpie::keyed(by_words_answer_or_beta, replies);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;
    let asked = Uuid::new_v4();
    say(&core, goal, ASK, asked, None).await;
    wait_settled(&s, conv).await;

    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND what = $2 AND state = 'open'";
    let todo: Uuid = q1(&s, open, &[&goal.0, &PAY]).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let measure = TaskId(q1(&s, sql, &[&goal.0, &"Measure the room"]).await);
    let ship: Uuid = q1(&s, sql, &[&goal.0, &SHIP]).await;
    let beta_turns = "SELECT count(*) FROM talk.turns t JOIN goals.goals g USING (conversation_id) WHERE g.task_id = $1";
    wait_runs(&s, measure, 1).await;
    passes().await;
    assert_eq!(
        sq1::<i64>(&s, "beta", beta_turns, &[&ship]).await,
        0,
        "handed dependent task waits before retry"
    );

    let url = format!("{}/goals/items/{}/talk", api(&core), goal.0);
    let body = json!({"parts": [{"type": "text", "text": AGAIN}], "id": Uuid::new_v4(), "retry_of": asked});
    let retry = tokio::spawn(async move {
        let r = http()
            .post(url)
            .header("x-lina-token", TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    });
    until("the retry did not start", async || {
        m.requests().iter().any(|r| by_words(r) == "again")
    })
    .await;
    answer_item(&core, todo, "Yes.").await;
    retry_gate.send(()).unwrap();
    let (status, stream) = retry.await.unwrap();
    assert_eq!(status, 200, "{stream}");

    let saved = "SELECT count(*) FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    until("the retry saved no task", async || {
        q1::<i64>(&s, saved, &[&goal.0, &ORDER]).await == 1
    })
    .await;
    let todos: Vec<Uuid> = col1(
        &s,
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND what = $2",
        &[&goal.0, &PAY],
    )
    .await;
    assert_eq!(todos.len(), 1, "retry opens no duplicate judgement to-do");

    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let fabric: Uuid = q1(&s, sql, &[&goal.0, &"Check fabric stock"]).await;
    until("the answer woke no turn", async || {
        m.requests()
            .iter()
            .any(|r| by_words_or_answer(r) == "answer")
    })
    .await;
    passes().await;
    until("the independent handoff was not driven", async || {
        sq1::<i64>(&s, "beta", beta_turns, &[&fabric]).await >= 1
    })
    .await;
    assert!(
        runs(&s, order).await.is_empty(),
        "retry dependent task waits through the answer turn"
    );
    assert_eq!(
        sq1::<i64>(&s, "beta", beta_turns, &[&ship]).await,
        0,
        "handed dependent task waits through the answer turn"
    );

    answer_gate.send(()).unwrap();
    wait_settled(&s, conv).await;
    wait_runs(&s, order, 1).await;
    until(
        "the handed dependent task was not driven after answer turn",
        async || sq1::<i64>(&s, "beta", beta_turns, &[&ship]).await >= 1,
    )
    .await;
}

#[tokio::test]
async fn invalid_waits_on_refuses_the_entire_plan_call() {
    let (db, s) = store("ground_wait_refuse_bad").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let said_sql = "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, speaker, content, content_sha256, native, ts)
        VALUES ('alpha:said', 'agent', 'alpha', $1, 'user', 'owner', 'Use oak.', 'x', $2, now()) RETURNING message_id";
    let msg_id: i64 = sq1(
        &s,
        "alpha",
        said_sql,
        &[
            &conv.to_string(),
            &json!({"ref": {"kind": "item", "id": goal.0.to_string()}}),
        ],
    )
    .await;
    let bad_unknown = json!({
        "decided": [{"said": PAY, "tier": 3, "why": WHY}],
        "add": [task_waits(ORDER, json!(["No such judgement"]))],
    });
    let bad_person = json!({
        "decided": [
            {"said": PAY, "tier": 3, "why": WHY},
            {"said": "Use oak.", "tier": 3, "by": "person", "message": msg_id},
        ],
        "add": [task_waits(ORDER, json!(["Use oak."]))],
    });
    let mut replies = vec![
        ("goal", call("plan", bad_unknown)),
        ("goal", call("plan", bad_person)),
    ];
    replies.extend(texts(6, "Refused bad waits_on."));
    let m = keyed(replies);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 3).await;
    wait_settled(&s, conv).await;

    let tasks: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.tasks WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    let todos: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.todos WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    let decs: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.decisions WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert_eq!(
        (tasks, todos, decs),
        (0, 0, 0),
        "refused calls write nothing"
    );
}

#[tokio::test]
async fn silence_never_settles_a_plan_judgement_even_while_independent_task_runs() {
    let (db, s) = store("ground_wait_silence").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let plan = json!({
        "decided": [{"said": PAY, "tier": 3, "why": WHY}],
        "add": [task_waits(ORDER, json!([PAY])), task_waits("Measure the room", json!([]))],
    });
    let mut replies = vec![("goal", call("plan", plan))];
    replies.extend(texts(6, "The person decides the deposit."));
    let m = keyed(replies);
    let _core = driver(&db, &m);
    let open =
        "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND state = 'open'";
    let todo = TodoId(wait_id(&s, "the tier 3 entry opened no to-do", open, goal.0).await);
    wait_settled(&s, conv).await;
    let sql = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = $2";
    let order = TaskId(q1(&s, sql, &[&goal.0, &ORDER]).await);
    let measure = TaskId(q1(&s, sql, &[&goal.0, &"Measure the room"]).await);

    wait_runs(&s, measure, 1).await;
    let card: (String, bool) = row2(
        &s,
        "SELECT recommend, auto_at IS NULL FROM goals.todos WHERE todo_id = $1",
        &[&todo.0],
    )
    .await;
    assert_eq!(card, (String::new(), true));

    let at = SystemTime::now();
    let waited = s
        .shared(async |tx| goals::todo_wait(tx, todo, at).await)
        .await;
    assert!(waited.is_err(), "a plan judgement refuses a silence wait");
    let went = goals::go_ahead(&s, chrono::DateTime::from(at)).await;
    assert!(went.is_empty(), "silence never settles a plan judgement");
    let heard = shared(&s, async |tx| {
        goals::todo_default(tx, todo, goals::Ending::Heard).await
    })
    .await;
    assert!(
        heard.is_none(),
        "a next message never settles a plan judgement"
    );
    passes().await;

    let state: String = q1(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        &[&todo.0],
    )
    .await;
    assert_eq!(state, "open");
    let defaults: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.decisions WHERE todo_id = $1 AND origin = 'default'",
        &[&todo.0],
    )
    .await;
    assert_eq!(defaults, 0);
    assert!(runs(&s, order).await.is_empty());
}
