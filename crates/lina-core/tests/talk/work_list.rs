//! work_list on the talk route (lina#1735): one call reads the open to-dos and the goals that are not done.

use chrono::NaiveDate;
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, Answer, Answered, NewTodo, OpenedBy, TodoId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, post, results};

const SENTENCE: &str = "Call this when you need your open to-dos and the goals that are not done, and this turn's \
    note did not list them.";

fn calls(calls: Vec<(&str, Value)>) -> Reply {
    Reply::Calls(
        calls
            .into_iter()
            .map(|(id, arguments)| (id.to_owned(), "work_list".to_owned(), arguments))
            .collect(),
    )
}

fn finish() -> Reply {
    Reply::Stream(vec!["Noted.".into()], None)
}

fn content_of(requests: &[Request], id: &str) -> String {
    requests
        .iter()
        .find_map(|request| {
            results(&request.body)
                .into_iter()
                .find(|(call, _)| call == id)
                .map(|(_, content)| content)
        })
        .unwrap_or_else(|| panic!("no result of {id}"))
}

fn result_of(requests: &[Request], id: &str) -> Value {
    serde_json::from_str(&content_of(requests, id)).unwrap()
}

fn lines(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{value}"))
        .iter()
        .map(|line| line.as_str().unwrap().to_owned())
        .collect()
}

fn offered(body: &Value) -> &str {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "work_list")
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap()
}

async fn goal(store: &Store, agent: &str, title: &str) -> Uuid {
    let id = AgentId::new(agent);
    let conversation: Uuid = store
        .scoped(&id, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), $1, 'goal', 'You drive one goal.')
                     RETURNING conversation_id",
                    &[&agent],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            work::goal_open(transaction, &id, conversation, title, "do it", None, None).await
        })
        .await
        .unwrap()
        .0
}

async fn view_line(store: &Store, id: Uuid) -> String {
    let (title, state, detail, line): (String, String, Vec<String>, String) = store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT title, state, detail, line FROM work.items WHERE item_id = $1",
                    &[&id],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
        })
        .await
        .unwrap();
    let mut text = format!("{title} (goal {id}): {state}");
    if !detail.is_empty() {
        text.push_str(" - ");
        text.push_str(&detail.join("; "));
    }
    if !line.is_empty() {
        text.push_str(". ");
        text.push_str(&line);
    }
    text
}

async fn todo(
    store: &Store,
    agent: &AgentId,
    what: &str,
    options: &[String],
    due: Option<NaiveDate>,
    minute: i32,
) -> Uuid {
    let new = NewTodo {
        goal: None,
        task: None,
        what,
        why: "it is waiting",
        recommend: "",
        material: "",
        once_key: None,
        options,
        due,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let id = store
        .shared(async |transaction| work::todo_open(transaction, agent, new).await)
        .await
        .unwrap()
        .unwrap()
        .0;
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    "UPDATE work.todos SET created_at = timestamptz '2026-01-01' + make_interval(mins => $2)
                     WHERE todo_id = $1",
                    &[&id, &minute],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    id
}

fn todo_line(
    id: Uuid,
    what: &str,
    choices: Option<&str>,
    due: Option<&str>,
    closed: bool,
) -> String {
    let mut line = format!("{id} {what}.");
    if let Some(choices) = choices {
        line.push_str(" Choices: ");
        line.push_str(choices);
        line.push('.');
    }
    line.push_str(" Where: your conversation.");
    if let Some(due) = due {
        line.push_str(" Due: ");
        line.push_str(due);
        line.push('.');
    }
    line.push_str(" Opened by agent.");
    if closed {
        line.push_str(" Closed.");
    }
    line
}

#[tokio::test]
async fn an_agent_lists_open_work_and_can_ask_for_a_span_of_days() {
    let database = support::database("talk_work_list");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let options = vec!["Tuesday".to_owned(), "Friday".to_owned()];
    let open_todo = todo(
        &store,
        &agent,
        "Pick the date",
        &options,
        Some(NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()),
        0,
    )
    .await;
    let closed_todo = todo(&store, &agent, "Send the form", &[], None, 1).await;
    let answered = store
        .shared(async |transaction| {
            work::todo_answer(transaction, TodoId(closed_todo), Answer::Text("sent")).await
        })
        .await
        .unwrap();
    assert!(matches!(answered, Answered::Ended(_)), "{answered:?}");
    let open_goal = goal(&store, "alpha", "Plan the trip").await;
    assert!(
        store
            .shared(async |transaction| {
                work::line_set(transaction, open_goal, "The train is booked.").await
            })
            .await
            .unwrap()
    );
    let done_goal = goal(&store, "alpha", "File the taxes").await;
    assert!(
        store
            .shared(async |transaction| {
                work::goal_done(
                    transaction,
                    lina_core::work::GoalId(done_goal),
                    Some("Filed."),
                    &[],
                    &[],
                )
                .await
            })
            .await
            .unwrap()
    );
    let open_goal_line = view_line(&store, open_goal).await;
    let done_goal_line = view_line(&store, done_goal).await;
    let magpie = Magpie::start(vec![
        calls(vec![
            ("call_open", json!({})),
            ("call_span", json!({"closed_days": 1, "done_days": 1})),
        ]),
        finish(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "What is open?").await;

    let sent = magpie.requests();
    assert_eq!(offered(&sent[0].body), SENTENCE);
    let open = result_of(&sent, "call_open");
    let span = result_of(&sent, "call_span");
    assert_eq!(
        lines(&open, "todos"),
        vec![todo_line(
            open_todo,
            "Pick the date",
            Some("Tuesday / Friday"),
            Some("2026-12-20"),
            false,
        )]
    );
    assert_eq!(lines(&open, "goals"), vec![open_goal_line.clone()]);
    assert!(open.get("more_todos").is_none());
    assert!(open.get("more_goals").is_none());
    assert_eq!(
        lines(&span, "todos"),
        vec![
            todo_line(
                open_todo,
                "Pick the date",
                Some("Tuesday / Friday"),
                Some("2026-12-20"),
                false,
            ),
            todo_line(closed_todo, "Send the form", None, None, true),
        ]
    );
    assert_eq!(lines(&span, "goals"), vec![open_goal_line, done_goal_line]);
}

#[tokio::test]
async fn a_list_past_twenty_is_twenty_lines_and_a_count() {
    let database = support::database("talk_work_list_long");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    for minute in 0..21 {
        todo(
            &store,
            &agent,
            &format!("item-{minute:02}"),
            &[],
            None,
            minute,
        )
        .await;
    }
    let magpie = Magpie::start(vec![calls(vec![("call_list", json!({}))]), finish()]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "List them.").await;

    let listed = result_of(&magpie.requests(), "call_list");
    let todos = lines(&listed, "todos");
    assert_eq!(todos.len(), 20);
    assert_eq!(listed["more_todos"], 1);
    assert!(listed.get("more_goals").is_none());
    assert!(todos[0].contains(" item-00."));
    assert!(todos[19].contains(" item-19."));
    assert!(todos.iter().all(|line| !line.contains(" item-20.")));
}

#[tokio::test]
async fn a_long_line_is_cut_so_the_result_fits_the_budget() {
    let database = support::database("talk_work_list_cut");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let long = "x".repeat(1_000);
    let long_title = "Plan the quay ".repeat(12);
    let long_goal = goal(&store, "alpha", &long_title).await;
    let agent = AgentId::new("alpha");
    let closed = todo(
        &store,
        &agent,
        &"Pick a day ".repeat(20),
        &["Tuesday".to_owned(), "Friday".to_owned()],
        None,
        0,
    )
    .await;
    let answered = store
        .shared(async |transaction| {
            work::todo_answer(transaction, TodoId(closed), Answer::Text("sent")).await
        })
        .await
        .unwrap();
    assert!(matches!(answered, Answered::Ended(_)), "{answered:?}");
    for n in 0..19 {
        let id = goal(&store, "alpha", &format!("g{n:02}")).await;
        assert!(
            store
                .shared(async |transaction| work::line_set(transaction, id, &long).await)
                .await
                .unwrap()
        );
    }
    let magpie = Magpie::start(vec![
        calls(vec![("call_cut", json!({"closed_days": 1}))]),
        finish(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "List them.").await;

    let content = content_of(&magpie.requests(), "call_cut");
    assert!(
        content.chars().count() <= 16_000,
        "{}",
        content.chars().count()
    );
    assert!(!content.contains("persisted-output"), "{content}");
    let listed: Value = serde_json::from_str(&content).unwrap();
    let goals = lines(&listed, "goals");
    assert_eq!(goals.len(), 20);
    assert!(goals.iter().all(|line| line.chars().count() <= 180));
    assert!(goals.iter().any(|line| line.starts_with("g00 (goal ")));
    let long_line = goals
        .iter()
        .find(|line| line.contains(&long_goal.to_string()))
        .unwrap();
    assert!(
        long_line.contains(&format!("(goal {long_goal}): running")),
        "{long_line}"
    );
    let todos = lines(&listed, "todos");
    assert_eq!(todos.len(), 1);
    assert!(
        todos[0].chars().count() <= 180,
        "{}",
        todos[0].chars().count()
    );
    assert!(todos[0].ends_with(" Closed."), "{todos:?}");
}

#[tokio::test]
async fn the_watcher_may_ask_for_every_agents_goals() {
    let database = support::database("talk_work_list_watch");
    for (agent, name) in [
        ("alpha", "Alpha"),
        ("beta", "Beta Keeper"),
        ("gamma", "Gamma"),
    ] {
        agent_named(&database, agent, name);
    }
    database.lina_core(&["person", "set", "--watch-agent", "alpha"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let beta = goal(&store, "beta", "Renew the quay").await;
    let magpie = Magpie::start(vec![
        calls(vec![("call_every", json!({"every": true}))]),
        finish(),
        calls(vec![
            ("call_refused", json!({"every": true})),
            ("call_own", json!({})),
        ]),
        finish(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Every goal.").await;
    post(&core, "gamma", "Every goal.").await;

    let sent = magpie.requests();
    let every = result_of(&sent, "call_every");
    let goals = lines(&every, "goals");
    assert_eq!(goals.len(), 1);
    assert!(goals[0].starts_with("Renew the quay (goal "));
    assert!(goals[0].contains(&format!("{beta}, kept by Beta Keeper):")));
    let refused = result_of(&sent, "call_refused");
    assert_eq!(
        refused["error"],
        "Only the agent that watches all goals can ask for every agent's goals."
    );
    assert!(!refused.to_string().contains("Renew the quay"));
    assert!(
        !lines(&result_of(&sent, "call_own"), "goals")
            .iter()
            .any(|line| line.contains("Renew the quay"))
    );
}

fn agent_named(database: &Database, agent: &str, name: &str) {
    database.lina_core(&[
        "agent",
        "set",
        agent,
        "--model",
        "test-model",
        "--display-name",
        name,
    ]);
}

#[tokio::test]
async fn a_held_todo_is_listed_as_open_to_the_agent_that_keeps_it() {
    let database = support::database("talk_work_list_held");
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let new = NewTodo {
        goal: None,
        task: None,
        what: "Pick the wood",
        why: "the cut waits",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: true,
        held: true,
        opened_by: OpenedBy::Agent,
    };
    let held = store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new("alpha"), new).await)
        .await
        .unwrap()
        .unwrap()
        .0;
    let magpie = Magpie::start(vec![
        calls(vec![
            ("now", json!({})),
            ("span", json!({"closed_days": 1})),
        ]),
        finish(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "What is open?").await;

    let requests = magpie.requests();
    let open = [todo_line(held, "Pick the wood", None, None, false)];
    assert_eq!(lines(&result_of(&requests, "now"), "todos"), open);
    assert_eq!(lines(&result_of(&requests, "span"), "todos"), open);
}
