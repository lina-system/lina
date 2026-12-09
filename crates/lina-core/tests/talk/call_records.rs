//! What a tool call of a turn on the engine leaves (lina#249): its row, the entry the history shows of its card, the
//! person's answer, and the agent of a secret it uses.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, events, history, owner, post, read, results, send, stop, turns};

const VAULT: &str = "test-vault";

/// A value in the vault, which no row and no history may hold.
const SECRET: &str = "a-password-of-some-length";

/// A command the danger rules ask about. It is carded, so it never runs here.
const PUSH: &str = "git push --force origin main";

fn calls(id: &str, tool: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.into(), tool.into(), arguments)])
}

fn says(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

/// A core with secrets on against a stand-in vault that holds one item, `mail`.
fn core_with_vault(database: &Database, magpie: &Magpie, name: &str) -> Core {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let vault = home.join("vault.json");
    fs::write(&vault, json!({"mail": {"password": SECRET}}).to_string()).unwrap();
    Core::launch(
        database,
        magpie,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
        ],
        &["--secrets", VAULT],
    )
}

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

/// The one open item that waits on the person.
async fn card(core: &Core) -> String {
    let listed: Value = client()
        .get(format!("{}/work/items?on_person=true", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{listed}");
    items[0]["id"].as_str().unwrap().to_owned()
}

/// Answers the item and waits until the answer's turn has ended: magpie got `requests`, the last of them that turn's,
/// and no turn is queued or running. A message posted while it runs would steer it instead.
async fn answer(
    database: &Database,
    core: &Core,
    item: &str,
    body: Value,
    magpie: &Magpie,
    requests: usize,
) {
    let answered = client()
        .post(format!("{}/work/items/{item}/answer", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    let deadline = Instant::now() + Duration::from_secs(60);
    while magpie.requests().len() < requests
        || turns(database)
            .await
            .iter()
            .any(|state| state == "queued" || state == "running")
    {
        assert!(Instant::now() < deadline, "the answer's turn never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The history's entries of questions and approvals.
fn questions(history: &Value) -> Vec<Value> {
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| matches!(message["role"].as_str(), Some("clarify" | "approval")))
        .cloned()
        .collect()
}

/// Each call row, in the order of its turn and then its id: what a reader of the table sees.
async fn rows(database: &Database) -> Vec<Value> {
    owner(database)
        .await
        .query(
            "SELECT jsonb_build_object('call', c.call_id, 'agent', c.agent_id, 'tool', c.tool_name,
                    'state', c.state, 'writes', c.writes, 'asked', c.question IS NOT NULL, 'answer', c.answer,
                    'turn', t.seq - min(t.seq) OVER ())
                FROM memory.tool_calls c JOIN memory.turns t USING (turn_id) ORDER BY t.seq, c.call_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

fn row(call: &str, tool: &str, turn: i64, asked: bool, answer: Option<&str>) -> Value {
    json!({"call": call, "agent": "alpha", "tool": tool, "state": "done", "writes": false,
        "asked": asked, "answer": answer, "turn": turn})
}

#[tokio::test]
async fn a_clarify_card_is_in_the_history_unanswered_and_then_with_the_persons_answer() {
    let database = support::database("engine_records_clarify");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(
            "call_clarify",
            "clarify",
            json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday"}),
        ),
        says("I will wait."),
        says("Friday it is."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Book the meeting.").await;

    let before = history(&core, "alpha").await;
    let entry = &questions(&before)[..];
    assert_eq!(entry.len(), 1, "{before}");
    assert_eq!(
        (&entry[0]["id"], &entry[0]["role"], &entry[0]["content"]),
        (
            &json!("call_clarify"),
            &json!("clarify"),
            &json!("Which day?")
        )
    );
    assert_eq!(
        entry[0]["question"],
        json!({"options": ["Monday", "Friday"], "recommend": "Friday", "state": "unanswered",
            "answer": null, "answered_by": null, "answered_at": null})
    );
    let messages = before["messages"].as_array().unwrap();
    let at = |wanted: &str| {
        messages
            .iter()
            // The stored message of the person starts with the app's date line.
            .position(|message| message["content"].as_str().unwrap().ends_with(wanted))
            .unwrap_or_else(|| panic!("no {wanted:?} in {before}"))
    };
    assert!(at("Book the meeting.") < at("Which day?") && at("Which day?") < at("I will wait."));

    let item = card(&core).await;
    answer(
        &database,
        &core,
        &item,
        json!({"rest": "as_recommended"}),
        &magpie,
        3,
    )
    .await;

    let after = history(&core, "alpha").await;
    let entry = &questions(&after)[0]["question"];
    assert_eq!(
        (&entry["state"], &entry["answer"], &entry["answered_by"]),
        (&json!("answered"), &json!("Friday"), &json!("person"))
    );
    assert!(entry["answered_at"].is_number());
    assert_eq!(
        rows(&database).await,
        [row("call_clarify", "clarify", 0, true, Some("Friday"))]
    );
}

/// The engine's own tool: only a call that became a card has a row, and the answer is the button or the words.
#[tokio::test]
async fn a_carded_command_is_in_the_history_with_a_no_or_with_the_persons_words() {
    let database = support::database("engine_records_ask");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls("call_ls", "bash", json!({"command": "true"})),
        calls("call_push", "bash", json!({"command": PUSH})),
        says("I will wait."),
        says("Left alone."),
        calls(
            "call_other",
            "bash",
            json!({"command": "git push --force origin release"}),
        ),
        says("I will wait."),
        says("As you say."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Push it.").await;

    let entry = questions(&history(&core, "alpha").await);
    assert_eq!(entry.len(), 1);
    assert_eq!(
        (&entry[0]["id"], &entry[0]["role"], &entry[0]["target"]),
        (&json!("call_push"), &json!("approval"), &json!(PUSH))
    );
    assert!(entry[0]["code"].is_string() && !entry[0]["content"].as_str().unwrap().is_empty());
    assert_eq!(
        entry[0]["question"]["options"],
        json!(["approve", "reject"])
    );
    assert_eq!(entry[0]["question"]["state"], "unanswered");

    let item = card(&core).await;
    answer(
        &database,
        &core,
        &item,
        json!({"option": "reject"}),
        &magpie,
        4,
    )
    .await;
    post(&core, "alpha", "Push the release branch.").await;
    post(&core, "alpha", "No, leave the branch.").await;

    let history = history(&core, "alpha").await;
    let answers: Vec<(Value, Value, Value)> = questions(&history)
        .iter()
        .map(|entry| {
            (
                entry["id"].clone(),
                entry["question"]["state"].clone(),
                entry["question"]["answer"].clone(),
            )
        })
        .collect();
    assert_eq!(
        answers,
        [
            (json!("call_push"), json!("answered"), json!("reject")),
            (
                json!("call_other"),
                json!("answered"),
                json!("No, leave the branch.")
            ),
        ]
    );
    let recorded: Vec<String> = rows(&database)
        .await
        .iter()
        .map(|row| row["call"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(recorded, ["call_push", "call_other"]);
}

#[tokio::test]
async fn a_secret_the_tool_uses_is_recorded_with_the_agent_before_and_after_a_card() {
    let name = "engine_records_secrets";
    let database = support::database(name);
    alpha(&database);
    let delete = json!({"action": "delete", "title": "mail"});
    let magpie = Magpie::start(vec![
        calls(
            "call_add",
            "secrets",
            json!({"action": "add", "title": "chat", "fields": [{"label": "password", "source": "generate"}]}),
        ),
        calls(
            "call_change",
            "secrets",
            json!({"action": "change", "title": "chat", "field": {"label": "password", "source": "generate"}}),
        ),
        calls("call_delete", "secrets", delete.clone()),
        says("I will wait."),
        calls("call_again", "secrets", delete),
        says("Deleted."),
    ]);
    let core = core_with_vault(&database, &magpie, name);

    post(
        &core,
        "alpha",
        "Store a chat login and delete the mail one.",
    )
    .await;

    let entry = questions(&history(&core, "alpha").await);
    assert_eq!(entry.len(), 1);
    assert_eq!(
        (&entry[0]["id"], &entry[0]["code"], &entry[0]["data"]),
        (
            &json!("call_delete"),
            &json!("secret_delete"),
            &json!({"title": "mail", "vault": VAULT})
        )
    );

    let item = card(&core).await;
    answer(
        &database,
        &core,
        &item,
        json!({"option": "approve"}),
        &magpie,
        6,
    )
    .await;

    let sent = magpie.requests();
    // The writes read the tool's own result, not a failure to store it.
    let result = |request: usize, call: &str| -> Value {
        let (_, text) = results(&sent[request].body)
            .into_iter()
            .find(|(id, _)| id == call)
            .unwrap_or_else(|| panic!("no result for {call}"));
        serde_json::from_str(&text).unwrap()
    };
    assert_eq!(
        result(2, "call_add"),
        json!({"action": "add", "title": "chat", "fields": ["password"], "vault": VAULT})
    );
    assert_eq!(
        result(2, "call_change"),
        json!({"action": "change", "title": "chat", "fields": ["password"], "vault": VAULT})
    );
    let (_, deleted) = results(&sent[5].body).pop().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&deleted).unwrap(),
        json!({"action": "delete", "title": "mail", "vault": VAULT})
    );
    let owner = owner(&database).await;
    let uses: Vec<(String, String, String)> = owner
        .query(
            "SELECT agent, action, call_id FROM work.secret_uses ORDER BY use_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let used = |action: &str, call: &str| ("alpha".to_owned(), action.to_owned(), call.to_owned());
    assert_eq!(
        uses,
        [
            used("add", "call_add"),
            used("change", "call_change"),
            used("delete", "call_again"),
        ]
    );
    // The approved repeat asked nobody.
    assert_eq!(
        rows(&database).await,
        [
            row("call_add", "secrets", 0, false, None),
            row("call_change", "secrets", 0, false, None),
            row("call_delete", "secrets", 0, true, Some("approve")),
            row("call_again", "secrets", 1, false, None),
        ]
    );
    let kept: String = owner
        .query_one(
            "SELECT string_agg(c::text, ' ') FROM memory.tool_calls c",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    // Fixed messages, so a failure does not print the value it found.
    assert!(!kept.contains(SECRET), "a call row holds a value");
    let shown = history(&core, "alpha").await.to_string();
    assert!(!shown.contains(SECRET), "the history holds a value");
}

/// A secret use waits in the store, which holds its tool call open: a stop ends it as unknown, and so does the next
/// core after one that died. Recovery adds no tool row, so the engine's own line is the call's one result.
#[tokio::test]
async fn a_call_cut_off_by_a_stop_or_a_dead_core_is_unknown_and_has_one_result() {
    let name = "engine_records_cut";
    let database = support::database(name);
    alpha(&database);
    let add = |id: &str| {
        calls(
            id,
            "secrets",
            json!({"action": "add", "title": id, "fields": [{"label": "password", "source": "generate"}]}),
        )
    };
    let magpie = Magpie::start(vec![add("call_stopped"), add("call_died"), says("Noted.")]);
    let core = core_with_vault(&database, &magpie, name);
    let owner = owner(&database).await;
    owner
        .batch_execute(
            "CREATE FUNCTION work.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(249); RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON work.secret_uses FOR EACH ROW EXECUTE FUNCTION work.hold();
            SELECT pg_advisory_lock(249);",
        )
        .await
        .unwrap();
    // The tool waits on its use's row, so its call is running.
    let running = async |call: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !owner
            .query_one(
                "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                        WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)
                    AND EXISTS (SELECT FROM memory.tool_calls WHERE call_id = $1 AND state = 'staged')",
                &[&call],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            assert!(Instant::now() < deadline, "{call} never ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };

    let mut stream = send(&core, "alpha", "Store a login.").await;
    running("call_stopped").await;
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut String::new(), None).await;
    let state = async |call: &str| -> String {
        owner
            .query_one(
                "SELECT state FROM memory.tool_calls WHERE call_id = $1",
                &[&call],
            )
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(state("call_stopped").await, "unknown");
    // The stopped call's write still waits in the store; it ends here.
    owner
        .batch_execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                WHERE datname = current_database() AND wait_event = 'advisory';",
        )
        .await
        .unwrap();

    let _stream = send(&core, "alpha", "Store another.").await;
    running("call_died").await;
    drop(core);
    let core = core_with_vault(&database, &magpie, name);
    assert_eq!(state("call_died").await, "unknown");
    owner
        .batch_execute("SELECT pg_advisory_unlock(249);")
        .await
        .unwrap();
    post(&core, "alpha", "Are you there?").await;

    let last = magpie.requests().pop().unwrap();
    let answered: Vec<String> = results(&last.body)
        .into_iter()
        .map(|(call, _)| call)
        .collect();
    assert_eq!(answered, ["call_stopped", "call_died"]);
    let stored: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.messages WHERE role = 'tool' AND tool_call_id = 'call_died'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 1);
}

/// A repeated id is a new call (docs/core/engine.md). In one turn the engine renames it, so the core stores a row for
/// it; in a later turn the core gets the id as sent, runs the tool, and the id keeps its first row.
#[tokio::test]
async fn a_host_call_with_a_repeated_id_runs_again_and_the_id_keeps_its_first_row() {
    let database = support::database("engine_records_repeat");
    alpha(&database);
    let list = || calls("call_list", "work_list", json!({}));
    let magpie = Magpie::start(vec![
        list(),
        list(),
        says("Listed."),
        list(),
        says("Again."),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "List my work.").await;
    let started: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame.event == "tool.started")
        .map(|frame| &frame.data["call_id"])
        .collect();
    assert_eq!(started, [&json!("call_list"), &json!("call_list_dup1")]);
    let ids = |request: usize| -> Vec<String> {
        results(&magpie.requests()[request].body)
            .into_iter()
            .map(|(call, _)| call)
            .collect()
    };
    assert_eq!(ids(2), ["call_list", "call_list_dup1"]);
    assert_eq!(
        rows(&database).await,
        [
            row("call_list", "work_list", 0, false, None),
            row("call_list_dup1", "work_list", 0, false, None),
        ]
    );

    let frames = post(&core, "alpha", "List it again.").await;
    let started: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame.event == "tool.started")
        .map(|frame| &frame.data["call_id"])
        .collect();
    // The tool ran again, and the core got the id as the model sent it, so the row of the first call stays as it was.
    assert_eq!(started, [&json!("call_list")]);
    assert_eq!(
        events(&frames)
            .iter()
            .filter(|event| **event == "tool.completed")
            .count(),
        1
    );
    // The model reads the repeat under a renamed id once the conversation is replayed to it.
    assert_eq!(ids(4), ["call_list", "call_list_dup1", "call_list_dup2"]);
    assert_eq!(
        rows(&database).await,
        [
            row("call_list", "work_list", 0, false, None),
            row("call_list_dup1", "work_list", 0, false, None),
        ]
    );
}
