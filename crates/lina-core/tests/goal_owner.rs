//! A goal session's decided entry says whose it is: the person's cites the message they said it in, and a citation
//! that is not theirs is refused with nothing written. An agent's tier-2 entry writes one notice (lina#1858).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTodo, OpenedBy};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const LINE: &str = "The work stands.";
const FINISH: &str = "Finish report: the work stands.";
const TOLD: &str = "It is done.";
const OAK: &str = "Use oak for the desk.";
const RECEIPT: &str = "Keep the receipt.";
const DRAWER: &str = "The drawer stays shallow.";
const HANDLE: &str = "The handle is brass.";
const LACQUER: &str = "Lacquer the top.";
const BECAUSE: &str = "The buyer asked for a hard finish.";
const SHELF: &str = "The shelf holds the books.";
const REFUSAL: &str = "a decided entry by the person needs the message they said it in";
const JUDGEMENT: &str = "a judgement is the person's to answer";
const WHICH_WOOD: &str = "Which wood for the desk?";

fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect()
}

fn joined(request: &Request) -> String {
    request.body["messages"].as_array().unwrap()[1..]
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The tool results the request carries: those of its own turn, which is all a goal's request holds.
fn tool_results(request: &Request) -> usize {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .count()
}

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("owner-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Reply::Calls(vec![(id, name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn done() -> Value {
    json!({"state": "done", "line": LINE, "worked": ["The rules followed the runs up."], "failed": []})
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

struct Opened {
    database: Database,
    store: Store,
    goal: GoalId,
    /// The person's message pointed at the goal from the app conversation.
    said: i64,
    /// An assistant message of the goal's own conversation.
    assistant: i64,
}

/// alpha's open goal with no task, the person's message about it, and one assistant message of the goal's conversation.
async fn open_goal(name: &str) -> Opened {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let agent = AgentId::new("alpha");
    let (app, conversation): (Uuid, Uuid) = store
        .scoped(&agent, async |transaction| {
            let mut made = Vec::new();
            for kind in ["app", "goal"] {
                made.push(
                    transaction
                        .query_one(
                            "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                             VALUES (gen_random_uuid(), 'alpha', $1, 'You drive one goal of alpha.')
                             RETURNING conversation_id",
                            &[&kind],
                        )
                        .await?
                        .get::<_, Uuid>(0),
                );
            }
            Ok((made[0], made[1]))
        })
        .await
        .unwrap();
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Make the desk",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let message =
        "INSERT INTO memory.messages (uid, source, agent_id, conversation_id, role, speaker, scope,
                                                 content, content_sha256, native, ts)
                   VALUES ($1, 'agent', 'alpha', $2, $3, $4, 'agent', $5, 'x', $6, now())
                   RETURNING message_id";
    let (said, assistant): (i64, i64) = store
        .scoped(&agent, async |transaction| {
            let pointed = json!({"ref": {"kind": "item", "id": goal.0.to_string()}});
            let said = transaction
                .query_one(
                    message,
                    &[
                        &"alpha:said",
                        &app.to_string(),
                        &"user",
                        &"owner",
                        &OAK,
                        &pointed,
                    ],
                )
                .await?
                .get(0);
            let assistant = transaction
                .query_one(
                    message,
                    &[
                        &"alpha:reply",
                        &conversation.to_string(),
                        &"assistant",
                        &"agent",
                        &RECEIPT,
                        &json!({}),
                    ],
                )
                .await?
                .get(0);
            Ok((said, assistant))
        })
        .await
        .unwrap();
    Opened {
        database,
        store,
        goal,
        said,
        assistant,
    }
}

async fn app_turns(store: &Store) -> Vec<String> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT t.state FROM memory.turns t JOIN memory.conversations c USING (conversation_id)
                     WHERE c.kind <> 'goal' ORDER BY t.seq",
                    &[],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap()
}

/// The goal's decisions in order: sentence, origin, message id.
async fn decisions(store: &Store, goal: GoalId) -> Vec<(String, String, Option<i64>)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT sentence, origin, message_id FROM work.decisions WHERE goal_id = $1 ORDER BY decision_id",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1), row.get(2))).collect())
        })
        .await
        .unwrap()
}

/// What each to-do is about.
async fn todos(store: &Store) -> Vec<String> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query("SELECT what FROM work.todos ORDER BY created_at", &[])
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

/// Every notice: its kind, its sentence, the item it is about.
async fn notices(store: &Store) -> Vec<(String, Option<String>, Option<Uuid>)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT kind, sentence, item_id FROM work.notices ORDER BY at",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

fn planned(entries: Value) -> Reply {
    call("plan", json!({"decided": entries}))
}

#[tokio::test]
async fn a_person_s_entry_cites_their_message_and_opens_no_to_do() {
    let opened = open_goal("goal_owner_person").await;
    let said = opened.said;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                planned(json!([
                    {"said": OAK, "tier": 3, "by": "person", "message": said},
                    {"said": LACQUER, "tier": 3, "why": BECAUSE},
                ])),
            ),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&opened.database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&opened.store).await == ["complete"]
    })
    .await;

    let first = joined(&asked(&magpie, "goal")[0]);
    assert!(
        first.contains(&format!("- message {said}: {OAK}")),
        "{first}"
    );
    assert_eq!(
        decisions(&opened.store, opened.goal).await,
        [
            (OAK.to_owned(), "person".to_owned(), Some(said)),
            (LACQUER.to_owned(), "agent".to_owned(), None),
        ]
    );
    assert_eq!(todos(&opened.store).await, [LACQUER]);
    drop(core);
}

/// A goal's turn reads only itself, so a session woken again may record the person's sentence again: the goal holds
/// it once (lina#2003).
#[tokio::test]
async fn a_person_s_sentence_recorded_on_two_wakes_is_held_once() {
    let opened = open_goal("goal_owner_once").await;
    let entry = json!([{"said": OAK, "tier": 3, "by": "person", "message": opened.said}]);
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", planned(entry.clone())),
            ("goal", text("Planned.")),
            ("goal", planned(entry)),
            ("goal", text("Planned.")),
        ],
    );
    let core = Core::start_with_args(&opened.database, &magpie, GOAL_DRIVER_ON);
    // The fourth request carries the second plan's result, so both plans have committed.
    until("the goal was not woken twice", async || {
        asked(&magpie, "goal").len() >= 4
    })
    .await;

    assert_eq!(
        decisions(&opened.store, opened.goal).await,
        [(OAK.to_owned(), "person".to_owned(), Some(opened.said))]
    );
    drop(core);
}

#[tokio::test]
async fn an_agent_s_tier_2_entry_writes_one_notice_and_a_tier_1_none() {
    let opened = open_goal("goal_owner_notice").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                planned(json!([{"said": HANDLE, "tier": 1}, {"said": DRAWER, "tier": 2}])),
            ),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&opened.database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&opened.store).await == ["complete"]
    })
    .await;

    assert_eq!(
        notices(&opened.store).await,
        [(
            "word".to_owned(),
            Some(DRAWER.to_owned()),
            Some(opened.goal.0)
        )]
    );
    drop(core);
}

#[tokio::test]
async fn a_citation_that_is_not_the_person_s_is_refused_and_nothing_is_written() {
    let opened = open_goal("goal_owner_refused").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                planned(json!([
                    {"said": HANDLE, "tier": 1},
                    {"said": OAK, "tier": 3, "by": "person", "message": opened.assistant},
                ])),
            ),
            (
                "goal",
                planned(json!([{"said": OAK, "tier": 3, "by": "person", "message": i64::MAX}])),
            ),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&opened.database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&opened.store).await == ["complete"]
    })
    .await;

    let requests = asked(&magpie, "goal");
    assert!(
        joined(&requests[1]).contains(REFUSAL),
        "{}",
        joined(&requests[1])
    );
    assert!(
        joined(&requests[2]).contains(REFUSAL),
        "{}",
        joined(&requests[2])
    );
    assert_eq!(decisions(&opened.store, opened.goal).await, []);
    drop(core);
}

/// A judgement is on the person's ground: the keeper's close on earlier talk or on evidence is refused in words and the
/// to-do stays open with no answer (lina#1858).
#[tokio::test]
async fn a_judgement_is_not_closed_on_earlier_talk_or_evidence() {
    let opened = open_goal("goal_owner_judgement").await;
    let todo = opened
        .store
        .shared(async |transaction| {
            let new = NewTodo {
                goal: Some(opened.goal),
                task: None,
                what: WHICH_WOOD,
                why: "the cut waits on it",
                recommend: "Oak",
                material: "",
                once_key: None,
                options: &[],
                due: None,
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            Ok(work::todo_open(transaction, &AgentId::new("alpha"), new)
                .await?
                .unwrap())
        })
        .await
        .unwrap();
    let close = |source: &str| {
        call(
            "todo_close",
            json!({"todo": todo.0, "answer": "Oak, as the person said", "source": source}),
        )
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", close("earlier")),
            ("goal", close("evidence")),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&opened.database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&opened.store).await == ["complete"]
    })
    .await;

    let requests = asked(&magpie, "goal");
    for request in &requests[1..3] {
        assert!(joined(request).contains(JUDGEMENT), "{}", joined(request));
    }
    let (state, answer): (String, Option<String>) = opened
        .store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT state, answer FROM work.todos WHERE todo_id = $1",
                    &[&todo.0],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await
        .unwrap();
    assert_eq!((state.as_str(), answer), ("open", None));
    drop(core);
}

/// The id the digest's direction line names, which is the message the goal was opened from; none is named when the goal
/// kept no link to it.
fn named_message(digest: &str) -> i64 {
    let named = digest
        .split_once("from message ")
        .and_then(|(_, rest)| rest.split(':').next()?.parse().ok());
    named.unwrap_or(i64::MAX)
}

/// One person message asks for two goals and the turn opens both: each goal keeps its link to the message.
#[tokio::test]
async fn two_goals_opened_from_one_message_each_cite_it() {
    let database = support::database("goal_owner_two");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let goals = [
        ("Make the desk", "Cut the oak.", OAK),
        ("Make the shelf", "Cut the pine.", SHELF),
    ];
    let magpie = Magpie::answering(move |request| {
        let tools = tool_results(request);
        if session(request) == "app" {
            return match goals.get(tools) {
                Some((title, direction, _)) => call(
                    "goal_open",
                    json!({"title": title, "purpose": "A piece of furniture", "direction": direction}),
                ),
                None => text(TOLD),
            };
        }
        let digest = joined(request);
        let Some((_, _, said)) = goals
            .iter()
            .find(|(title, ..)| digest.contains(&format!("Goal: {title}")))
        else {
            panic!("{digest}")
        };
        if tools > 0 {
            return text("Planned.");
        }
        let by =
            json!({"said": said, "tier": 3, "by": "person", "message": named_message(&digest)});
        planned(json!([by]))
    });
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Make me a desk and a shelf."}))
        .send()
        .await
        .unwrap();
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("event: run.completed")
    );
    // A request that carries a plan's result follows that plan's commit. The driver wakes a goal with no task again,
    // so a count of requests would take one goal's second wake for the other's plan.
    until("a goal was not planned", async || {
        let asked = asked(&magpie, "goal");
        goals.iter().all(|(title, ..)| {
            asked.iter().any(|request| {
                tool_results(request) > 0 && joined(request).contains(&format!("Goal: {title}"))
            })
        })
    })
    .await;

    let said: i64 = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT message_id FROM memory.messages WHERE role = 'user' AND speaker = 'owner'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    for (title, direction, sentence) in goals {
        let digest = asked(&magpie, "goal")
            .iter()
            .map(joined)
            .find(|digest| digest.contains(&format!("Goal: {title}")))
            .unwrap();
        assert!(
            digest.contains(&format!(
                "Direction, the person's from message {said}: {direction}"
            )),
            "{digest}"
        );
        let goal: Uuid = store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one("SELECT goal_id FROM work.goals WHERE title = $1", &[&title])
                    .await?
                    .get(0))
            })
            .await
            .unwrap();
        assert_eq!(
            decisions(&store, GoalId(goal)).await,
            [(sentence.to_owned(), "person".to_owned(), Some(said))]
        );
    }
    drop(core);
}
