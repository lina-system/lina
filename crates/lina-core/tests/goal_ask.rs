//! A stuck goal and a goal stopped at its limits each open one to-do of data. The goal's agent writes the sentence in
//! one request, and that sentence goes through the same language check as a reply. A Korean sentence that names a
//! Latin term is kept. A Spanish sentence for an English title is not. A reply of more than one line is not kept. A
//! failed request leaves the line empty. One sentence that never returns does not hold another goal's pass, and the
//! to-do is already open while it is out.

mod server;
mod support;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, TaskId, TaskKind};
use lina_mock_magpie as magpie;
use magpie::{Magpie, Reply, Request};
use server::{Core, GOAL_DRIVER_ON};
use support::Database;
use uuid::Uuid;

const BANNED: [&str; 6] = [
    "is stuck",
    "Tell it what to change",
    "Say whether",
    "it used its",
    "three wakes changed nothing",
    "its session made no progress in three tries",
];

const NO_PROGRESS: &str = "The search for chair vendors made no progress.";
const RECORDED: &str = "API 개선 완료";
const SPANISH: &str = "Buscar proveedores de sillas";
const CLOSED: &str = "closed early";
const TWO_LINES: &str = "The search made no progress.\nYou should change the plan.";
const SPLIT: &str = "split the reply";
const RUNS_LINE: &str = "Listing the mills used every run.";
const ERROR: &str = "provider closed the stream";

#[derive(Debug)]
struct Case {
    title: &'static str,
    key: &'static str,
    what: &'static str,
    why: &'static str,
    recommend: &'static str,
    options: &'static [&'static str],
    line: &'static str,
    /// `stuck` or `limit`, the once-key's prefix.
    prefix: &'static str,
    goal_state: &'static str,
    state_why: &'static str,
    /// Stuck asks must not clear the streak. A stop clears it on its own.
    wake_tries: Option<i32>,
}

#[derive(Debug)]
struct Got {
    what: String,
    why: String,
    recommend: String,
    line: String,
    once_key: String,
    options: Vec<String>,
    open: bool,
    goal_state: String,
    state_why: String,
    wake_tries: i32,
    cards: i64,
    card: String,
    on_person: bool,
}

fn cases() -> [Case; 6] {
    [
        Case {
            title: "Find chair vendors",
            key: "no_progress",
            what: "stuck",
            why: "no_progress",
            recommend: "change",
            options: &["change", "stop"],
            line: NO_PROGRESS,
            prefix: "stuck",
            goal_state: "open",
            state_why: "",
            wake_tries: Some(3),
        },
        Case {
            // Latin letters outnumber the Hangul in the title. The sentence names the same term and is still Korean.
            title: "API 개선",
            key: "recorded",
            what: "stuck",
            why: ERROR,
            recommend: "change",
            options: &["change", "stop"],
            line: RECORDED,
            prefix: "stuck",
            goal_state: "open",
            state_why: "",
            wake_tries: Some(3),
        },
        Case {
            title: "Order more chairs",
            key: "spanish",
            what: "stuck",
            why: CLOSED,
            recommend: "change",
            options: &["change", "stop"],
            line: "",
            prefix: "stuck",
            goal_state: "open",
            state_why: "",
            wake_tries: Some(3),
        },
        Case {
            title: "Pack the chairs",
            key: "split",
            what: "stuck",
            why: SPLIT,
            recommend: "change",
            options: &["change", "stop"],
            line: "",
            prefix: "stuck",
            goal_state: "open",
            state_why: "",
            wake_tries: Some(3),
        },
        Case {
            title: "Ship the chairs",
            key: "wakes",
            what: "stopped",
            why: "wakes",
            recommend: "continue",
            options: &["continue", "stop"],
            line: "",
            prefix: "limit",
            goal_state: "stopped",
            state_why: "wakes",
            wake_tries: None,
        },
        Case {
            title: "List the mills",
            key: "runs",
            what: "stopped",
            why: "runs",
            recommend: "continue",
            options: &["continue", "stop"],
            line: RUNS_LINE,
            prefix: "limit",
            goal_state: "stopped",
            state_why: "runs",
            wake_tries: None,
        },
    ]
}

fn replies() -> Vec<(&'static str, Reply)> {
    vec![
        (
            "no_progress",
            Reply::Stream(vec![NO_PROGRESS.to_owned()], None),
        ),
        ("recorded", Reply::Stream(vec![RECORDED.to_owned()], None)),
        ("spanish", Reply::Stream(vec![SPANISH.to_owned()], None)),
        ("split", Reply::Stream(vec![TWO_LINES.to_owned()], None)),
        (
            "wakes",
            Reply::Status(500, r#"{"error":{"message":"magpie broke"}}"#.to_owned()),
        ),
        ("runs", Reply::Stream(vec![RUNS_LINE.to_owned()], None)),
    ]
}

/// The sentence request is keyed by the cause it carries. A goal stopped at a limit also ends, and its end's turn is
/// not an ask. Anything else is not that request.
fn ask_key(request: &Request) -> &'static str {
    let text = user_text(request);
    // A note of the conversation's step may follow the end's material, so the whole body is read.
    if request
        .body
        .to_string()
        .contains("Why you are woken: this goal ended.")
    {
        "end"
    } else if text.contains("cause: no_progress") {
        "no_progress"
    } else if text.contains(&format!("cause: {ERROR}")) {
        "recorded"
    } else if text.contains(&format!("cause: {CLOSED}")) {
        "spanish"
    } else if text.contains(&format!("cause: {SPLIT}")) {
        "split"
    } else if text.contains("cause: wakes") {
        "wakes"
    } else if text.contains("cause: runs") {
        "runs"
    } else {
        "other"
    }
}

fn user_text(request: &Request) -> &str {
    request.body["messages"]
        .as_array()
        .and_then(|messages| {
            messages.iter().rev().find_map(|message| {
                (message["role"] == "user")
                    .then(|| message["content"].as_str())
                    .flatten()
            })
        })
        .unwrap_or("")
}

fn core_words(text: &str) -> bool {
    BANNED.iter().any(|words| text.contains(words))
}

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

async fn open_goal(store: &Store, title: &str, tasks: Vec<NewTask>) -> (GoalId, Uuid, Vec<TaskId>) {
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
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                title,
                "do it well",
                None,
                None,
            )
            .await?;
            let tasks = if tasks.is_empty() {
                Vec::new()
            } else {
                work::plan_change(transaction, goal, &tasks, &[]).await?
            };
            Ok((goal, conversation, tasks))
        })
        .await
        .unwrap()
}

fn one_task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title}: RESULT.md names the notes."),
        kind: TaskKind::Other { doer: None },
        brief: format!("{title}, and upload the notes."),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

async fn set_counts(store: &Store, goal: GoalId, wake_tries: i32, wakes: i32) {
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    "UPDATE work.goals SET wake_tries = $2, wakes = $3 WHERE goal_id = $1",
                    &[&goal.0, &wake_tries, &wakes],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn fail_turn(store: &Store, conversation: Uuid, error: &str) {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            transaction
                .execute(
                    "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model,
                                                reasoning_effort, error, ended_at)
                     VALUES (gen_random_uuid(), 'alpha', $1, 'failed', 'test-model', 'medium', $2, now())",
                    &[&conversation, &error],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn cancel_runs(store: &Store, task: TaskId) {
    store
        .shared(async |transaction| {
            for attempt in 1..=40 {
                transaction
                    .execute(
                        "INSERT INTO work.runs (run_id, task_id, attempt, brief, started_by, state)
                         VALUES (gen_random_uuid(), $1, $2, 'list the mills', 'plan', 'cancelled')",
                        &[&task.0, &attempt],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

async fn prepare(store: &Store) -> Vec<(GoalId, Case)> {
    let mut opened = Vec::new();
    for case in cases() {
        let tasks = if case.key == "runs" {
            vec![one_task("List mills")]
        } else {
            Vec::new()
        };
        let (goal, conversation, tasks) = open_goal(store, case.title, tasks).await;
        if case.key == "recorded" {
            fail_turn(store, conversation, ERROR).await;
        }
        if case.key == "spanish" {
            fail_turn(store, conversation, CLOSED).await;
        }
        if case.key == "split" {
            fail_turn(store, conversation, SPLIT).await;
        }
        if case.key == "runs" {
            cancel_runs(store, tasks[0]).await;
        }
        let (tries, wakes) = match case.key {
            "wakes" => (0, 60),
            "runs" => (0, 0),
            _ => (3, 0),
        };
        set_counts(store, goal, tries, wakes).await;
        opened.push((goal, case));
    }
    opened
}

async fn got(store: &Store, goal: GoalId) -> Option<Got> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let Some(row) = transaction
                .query_opt(
                    "SELECT todo_id, what, why, recommend, line, once_key, options, state
                     FROM work.todos WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
            else {
                return Ok(None);
            };
            let todo: Uuid = row.get(0);
            let goal_row = transaction
                .query_one(
                    "SELECT state, state_why, wake_tries FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            let card = transaction
                .query_one(
                    "SELECT count(*), coalesce(string_agg(content, chr(10)), '')
                     FROM memory.messages WHERE native #>> '{ref,id}' = $1",
                    &[&todo.to_string()],
                )
                .await?;
            let on_person = transaction
                .query_one(
                    "SELECT on_person FROM work.items WHERE item_id = $1",
                    &[&todo],
                )
                .await?
                .get(0);
            Ok(Some(Got {
                on_person,
                what: row.get(1),
                why: row.get(2),
                recommend: row.get(3),
                line: row.get(4),
                once_key: row.get(5),
                options: row.get(6),
                open: row.get::<_, String>(7) == "open",
                goal_state: goal_row.get(0),
                state_why: goal_row.get(1),
                wake_tries: goal_row.get(2),
                cards: card.get(0),
                card: card.get(1),
            }))
        })
        .await
        .unwrap()
}

async fn shown(store: &Store) -> String {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT coalesce(string_agg(content, chr(10)), '') FROM memory.messages",
                    &[],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap()
}

fn request_gap(case: &Case, requests: &[Request]) -> Option<String> {
    let mine: Vec<&Request> = requests
        .iter()
        .filter(|request| ask_key(request) == case.key)
        .collect();
    if mine.len() != 1 {
        return Some(format!("{} requests: {}", case.key, mine.len()));
    }
    let request = mine[0];
    let text = user_text(request);
    let tools = request.body["tools"].as_array();
    let wanted = [
        format!("goal: {}", case.title),
        format!("state: {}", case.what),
        format!("cause: {}", case.why),
        format!("recommend: {}", case.recommend),
    ];
    if tools.is_some_and(|tools| !tools.is_empty())
        || wanted.iter().any(|line| !text.contains(line))
    {
        return Some(format!("{} request was not the data: {text}", case.key));
    }
    None
}

fn gap(case: &Case, goal: GoalId, got: &Got, requests: &[Request]) -> Option<String> {
    let mut gaps = Vec::new();
    let options: Vec<&str> = case.options.to_vec();
    let got_options: Vec<&str> = got.options.iter().map(String::as_str).collect();
    if got.what != case.what
        || got.why != case.why
        || got.recommend != case.recommend
        || got_options != options
        || !got.options.iter().any(|option| option == case.recommend)
        || got.line != case.line
        || got.once_key != format!("{}:{}", case.prefix, goal.0)
        || !got.open
        || got.goal_state != case.goal_state
        || got.state_why != case.state_why
        || got.cards != 1
        // The core's own to-do is never held.
        || !got.on_person
        || !got.card.is_empty()
        || case.wake_tries.is_some_and(|tries| got.wake_tries != tries)
    {
        gaps.push(format!("{case:?} got {got:?}"));
    }
    if let Some(request) = request_gap(case, requests) {
        gaps.push(request);
    }
    if gaps.is_empty() {
        None
    } else {
        Some(gaps.join("; "))
    }
}

fn written_by_core(got: &Got, messages: &str) -> bool {
    let fields = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}",
        got.what, got.why, got.recommend, got.line, got.state_why, got.card, messages
    );
    core_words(&fields)
}

async fn check(store: &Store, magpie: &Magpie, goals: &[(GoalId, Case)]) -> Result<(), String> {
    let requests = magpie.requests();
    let messages = shown(store).await;
    if core_words(&messages) {
        return Err(format!("core wrote into a message: {messages}"));
    }
    let others = requests
        .iter()
        .filter(|request| ask_key(request) == "other")
        .count();
    if others != 0 {
        return Err(format!("a request was not one of the asks: {others}"));
    }
    let mut waiting = Vec::new();
    let mut banned = Vec::new();
    for (goal, case) in goals {
        let Some(got) = got(store, *goal).await else {
            waiting.push(format!("{} has no to-do yet", case.key));
            continue;
        };
        if written_by_core(&got, &messages) {
            banned.push(format!("{}: {got:?}", case.key));
            continue;
        }
        if let Some(gap) = gap(case, *goal, &got, &requests) {
            waiting.push(gap);
        }
    }
    if !banned.is_empty() {
        return Err(format!("core wrote: {}", banned.join("\n")));
    }
    if waiting.is_empty() {
        Ok(())
    } else {
        Err(waiting.join("\n"))
    }
}

#[tokio::test]
async fn a_stuck_or_stopped_goal_asks_with_data_and_its_agent_writes_the_sentence() {
    let (database, store) = store("goal_ask").await;
    let goals = prepare(&store).await;
    let magpie = Magpie::keyed(ask_key, replies());
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match check(&store, &magpie, &goals).await {
            Ok(()) => break,
            Err(error) => {
                assert!(!error.starts_with("core wrote"), "{error}");
                assert!(Instant::now() < deadline, "{error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    check(&store, &magpie, &goals)
        .await
        .unwrap_or_else(|error| panic!("a later pass changed the ask: {error}"));
    drop(core);
}

async fn runs_of(store: &Store, goal: GoalId) -> i64 {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT count(*) FROM work.runs r
                     JOIN work.tasks t USING (task_id)
                     WHERE t.goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap()
}

/// A sentence that never returns is one request of its own. The next goal still gets a pass: its ready task is queued
/// while that request is held.
#[tokio::test]
async fn a_stalled_sentence_does_not_delay_another_goals_pass() {
    let (database, store) = store("goal_ask_stall").await;
    let (stuck, _, _) = open_goal(&store, "Find chair vendors", Vec::new()).await;
    set_counts(&store, stuck, 3, 0).await;
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::keyed(
        ask_key,
        vec![(
            "no_progress",
            Reply::Gated(vec![NO_PROGRESS.to_owned()], gate),
        )],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let started = Instant::now();
    while !magpie
        .requests()
        .iter()
        .any(|request| ask_key(request) == "no_progress")
    {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the sentence request never started"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let open = got(&store, stuck)
        .await
        .expect("the to-do is already open while its sentence is still out");
    assert!(open.open);
    assert_eq!(open.line, "");
    assert_eq!(open.what, "stuck");
    let (other, _, _) = open_goal(&store, "Count the chairs", vec![one_task("Count chairs")]).await;
    let opened = Instant::now();
    while runs_of(&store, other).await == 0 {
        assert!(
            opened.elapsed() < Duration::from_secs(15),
            "a stalled sentence held the next pass for {:?}",
            opened.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    release.send(()).unwrap();
    drop(core);
}
