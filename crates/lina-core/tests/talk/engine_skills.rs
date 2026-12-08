//! A skill's variable on a turn on the engine (lina#298): the person answers a secret question's to-do on its item,
//! and the value reaches the commands `bash` runs for that conversation through their environment alone. It is in
//! no row, no session line, no file of the core's home and not in the engine's own environment, and a command that
//! prints it shows the model a mask.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, owner, post, results, turns};

/// The value the person gives; only a command's environment may hold it.
const SECRET: &str = "synthetic-secret-6612";

const VARIABLE: &str = "LINA_TEST_SKILL_TOKEN";

fn bash(id: &str, command: &str) -> Reply {
    Reply::Calls(vec![(
        id.into(),
        "bash".into(),
        json!({"command": command}),
    )])
}

fn says(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

/// The text of the result of call `id` in the last request to magpie.
fn result(magpie: &Magpie, id: &str) -> String {
    let sent = magpie.requests();
    let (_, text) = results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    text
}

/// Until magpie got `requests` and no turn is queued or running.
async fn settled(database: &Database, magpie: &Magpie, requests: usize) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while magpie.requests().len() < requests
        || turns(database)
            .await
            .iter()
            .any(|state| state == "queued" || state == "running")
    {
        assert!(Instant::now() < deadline, "the turn never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// After a first turn that only says hello (one request), the to-do a secret question for [`VARIABLE`] became, in
/// alpha's conversation, answered on its item with [`SECRET`]; the answer's turn has ended once magpie got `requests`.
async fn answered(database: &Database, magpie: &Magpie, requests: usize) -> Core {
    let core = Core::start(database, magpie);
    post(&core, "alpha", "Hello.").await;
    let conversation: Uuid = owner(database)
        .await
        .query_one("SELECT conversation_id FROM memory.turns LIMIT 1", &[])
        .await
        .unwrap()
        .get(0);
    // The key a secret question's to-do carries: its conversation, kind, content version and variable.
    let once_key = format!("question:{conversation}:clarify:5ec2e7:{VARIABLE}");
    let what = format!("The skill 'deploy' needs {VARIABLE}. Enter its value.");
    let options = ["Skip".to_owned()];
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let keeper = AgentId::new("alpha");
    let todo = store
        .scoped(&keeper, async |transaction| {
            let new = NewTodo {
                goal: None,
                task: None,
                what: &what,
                why: "",
                recommend: "",
                material: "",
                once_key: Some(&once_key),
                options: &options,
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &keeper, new).await
        })
        .await
        .unwrap()
        .unwrap();
    let api = core.agents.strip_suffix("/agents").unwrap();
    let posted = client()
        .post(format!("{api}/work/items/{}/answer", todo.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 200);
    settled(database, magpie, requests).await;
    core
}

/// Every file under `folder` whose bytes hold the value.
fn holding(folder: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            holding(&path, found);
        } else if kind.is_file()
            && fs::read(&path).is_ok_and(|bytes| {
                bytes
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes())
            })
        {
            found.push(path.display().to_string());
        }
    }
}

/// Fails, without printing the value, if a request to magpie, a row of these tables, the core's log or a file of its
/// home holds it.
async fn held_nowhere(database: &Database, magpie: &Magpie, core: &Core) {
    let requests: Vec<String> = magpie
        .requests()
        .iter()
        .map(|request| request.body.to_string())
        .collect();
    assert!(
        !requests.join("\n").contains(SECRET),
        "a request to magpie shows the value"
    );
    assert!(
        !core.stderr().join("\n").contains(SECRET),
        "the core's log shows the value"
    );
    let owner = owner(database).await;
    for table in [
        "work.todos",
        "memory.messages",
        "memory.tool_calls",
        "memory.turns",
        "memory.session_lines",
    ] {
        let found: i64 = owner
            .query_one(
                format!(
                    "SELECT count(*) FROM {table} AS kept WHERE strpos(to_jsonb(kept)::text, $1) > 0"
                )
                .as_str(),
                &[&SECRET],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(found, 0, "{table} holds the value");
    }
    let mut found = Vec::new();
    holding(&core.home, &mut found);
    assert!(found.is_empty(), "files hold the value: {found:?}");
}

/// The length of the variable, then how many times the environment the engine was started with names it: `none` when
/// no process above the command is the engine.
fn length_and_engine_env() -> String {
    format!(
        r#"e=none; p=$$; while [ "$p" -gt 1 ]; do if [ "$(basename "$(readlink /proc/$p/exe)")" = lina-engine ]; then e=$(tr '\0' '\n' < /proc/$p/environ | grep -c '^{VARIABLE}='); break; fi; p=$(cut -d' ' -f4 /proc/$p/stat); done; printf '%s %s' "${{#{VARIABLE}}}" "$e""#
    )
}

#[tokio::test]
async fn an_answer_to_a_secret_todo_reaches_later_commands_and_nothing_else() {
    let database = support::database("engine_skills_env");
    alpha(&database);
    let magpie = Magpie::start(vec![
        says("Hi."),
        bash("call_len", &length_and_engine_env()),
        says("The token is set."),
        bash("call_again", &length_and_engine_env()),
        says("Still set."),
    ]);
    let core = answered(&database, &magpie, 3).await;
    assert_eq!(result(&magpie, "call_len").trim(), "21 0");

    // A later turn starts an engine of its own, and its commands get the value again.
    let frames = post(&core, "alpha", "Deploy again.").await;
    settled(&database, &magpie, 5).await;

    assert!(
        !format!("{frames:?}").contains(SECRET),
        "a stream frame shows the value"
    );

    assert_eq!(result(&magpie, "call_again").trim(), "21 0");
    held_nowhere(&database, &magpie, &core).await;
}

#[tokio::test]
async fn a_command_that_prints_the_value_shows_the_model_a_mask() {
    let database = support::database("engine_skills_mask");
    alpha(&database);
    let magpie = Magpie::start(vec![
        says("Hi."),
        bash("call_print", &format!("printenv {VARIABLE}")),
        says("Printed."),
    ]);
    let core = answered(&database, &magpie, 3).await;

    let printed = result(&magpie, "call_print");
    assert!(
        printed.contains(lina_core::redact::SECRET),
        "the result shows no mask"
    );
    held_nowhere(&database, &magpie, &core).await;
    let lines: Vec<Value> = owner(&database)
        .await
        .query("SELECT to_jsonb(l) FROM memory.session_lines l", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.to_string().contains(lina_core::redact::SECRET)),
        "no session line holds the masked result"
    );
}
