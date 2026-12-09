//! Skills on a turn on the engine (lina#298): skills_list and skill_view are host tools, and a variable a skill needs
//! is asked as a card. The person's answer on its item reaches the commands `bash` runs for that conversation through
//! their environment alone. It is in no row, no session line, no file of the core's home and not in the engine's own
//! environment, a command that prints it shows the model a mask, and a restart forgets it.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, history, owner, post, results, turns, written};

/// The value the person gives; only a command's environment may hold it.
const SECRET: &str = "synthetic-secret-6612";

const VARIABLE: &str = "SKILL_TEST_TOKEN";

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

/// What the command of call `id` printed on its first line. The engine adds how long a command took when that is
/// over a second.
fn printed(magpie: &Magpie, id: &str) -> String {
    result(magpie, id)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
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
    answered_with(database, magpie, requests, SECRET).await
}

/// [`answered`] with this value.
async fn answered_with(database: &Database, magpie: &Magpie, requests: usize, value: &str) -> Core {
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
        .json(&json!({"text": value}))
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
        "memory.sources",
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
    assert_eq!(printed(&magpie, "call_len"), "21 0");

    // A later turn starts an engine of its own, and its commands get the value again.
    let frames = post(&core, "alpha", "Deploy again.").await;
    settled(&database, &magpie, 5).await;

    assert!(
        !format!("{frames:?}").contains(SECRET),
        "a stream frame shows the value"
    );

    assert_eq!(printed(&magpie, "call_again"), "21 0");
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

/// An output too long to show whole is saved by the engine as a file of its own, which is masked as the result is.
#[tokio::test]
async fn a_long_output_that_holds_the_value_is_saved_masked() {
    let database = support::database("engine_skills_long");
    alpha(&database);
    let magpie = Magpie::start(vec![
        says("Hi."),
        bash(
            "call_long",
            &format!("printenv {VARIABLE}; seq 1 400000; printenv {VARIABLE}"),
        ),
        says("Printed."),
    ]);
    let core = answered(&database, &magpie, 3).await;

    let printed = result(&magpie, "call_long");
    assert!(printed.contains("400000"), "the result has no end");
    held_nowhere(&database, &magpie, &core).await;
}

/// Writes the skill `folder`/SKILL.md with this frontmatter and body.
fn skill(folder: &Path, frontmatter: &str, body: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\n{frontmatter}\n---\n{body}"),
    )
    .unwrap();
}

/// The library skill `deploy`, which needs [`VARIABLE`].
fn deploy(home: &Path) {
    skill(
        &home.join("skills/deploy"),
        &format!(
            "name: deploy\ndescription: Deploys the site.\nrequired_environment_variables:\n  - name: {VARIABLE}\n    prompt: The deploy token"
        ),
        "# Deploy\n\nRun the deploy script.\n",
    );
}

fn calls(calls: &[(&str, &str, Value)]) -> Reply {
    Reply::Calls(
        calls
            .iter()
            .map(|(id, name, arguments)| ((*id).to_owned(), (*name).to_owned(), arguments.clone()))
            .collect(),
    )
}

fn view(id: &str, name: &str) -> Reply {
    calls(&[(id, "skill_view", json!({"name": name}))])
}

/// The result of host tool call `id` in the last request to magpie, parsed.
fn parsed(magpie: &Magpie, id: &str) -> Value {
    serde_json::from_str(&result(magpie, id)).unwrap()
}

fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// The person's open items.
async fn on_person(core: &Core) -> Vec<Value> {
    let listed: Value = client()
        .get(format!("{}/work/items?on_person=true", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    listed["items"].as_array().unwrap().clone()
}

/// Answers the one open item, a card skill_view opened for [`VARIABLE`], with `body`, and waits until the answer's turn
/// has ended once magpie got `requests`.
async fn answer_card(
    database: &Database,
    core: &Core,
    magpie: &Magpie,
    body: Value,
    requests: usize,
) {
    let todos = on_person(core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert!(
        todos[0]["title"].as_str().unwrap().contains(VARIABLE),
        "{todos:?}"
    );
    let answered = client()
        .post(format!(
            "{}/work/items/{}/answer",
            api(core),
            todos[0]["id"].as_str().unwrap()
        ))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    settled(database, magpie, requests).await;
}

/// The call's result says it waits on the person's card.
fn carded(magpie: &Magpie, id: &str) {
    let waiting = parsed(magpie, id);
    assert!(waiting["asked"].is_string(), "{waiting}");
}

#[tokio::test]
async fn the_model_lists_skills_then_views_one() {
    let database = support::database("engine_skills_view");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(&[("call_list", "skills_list", json!({}))]),
        view("call_view", "meeting-notes"),
        says("Notes are ready."),
    ]);
    let core = Core::start(&database, &magpie);
    let folder = core.home.join("skills/notes/meeting-notes");
    skill(
        &folder,
        "name: meeting-notes\ndescription: Writes meeting notes.",
        "# Meeting notes\n\nCopy ${HERMES_SKILL_DIR}/templates/notes.md and fill it in.\n",
    );
    fs::create_dir_all(folder.join("templates")).unwrap();
    fs::write(folder.join("templates/notes.md"), "## Attendees\n").unwrap();

    post(&core, "alpha", "Take notes of the meeting.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let note = sent[0].body.to_string();
    assert!(note.contains("with skill_view(name)"), "{note}");
    let listed = parsed(&magpie, "call_list");
    assert!(
        listed["skills"]
            .as_array()
            .unwrap()
            .contains(&json!({"name": "meeting-notes", "description": "Writes meeting notes."})),
        "{listed}"
    );
    let viewed = parsed(&magpie, "call_view");
    assert_eq!(viewed["name"], "meeting-notes");
    let content = viewed["content"].as_str().unwrap();
    assert!(!content.contains("${HERMES_SKILL_DIR}"), "{content}");
    let placed = |folder: &Path| {
        content.contains(&format!(
            "Copy {}/templates/notes.md and fill it in.",
            folder.display()
        ))
    };
    assert!(
        placed(folder.as_path()) || placed(fs::canonicalize(&folder).unwrap().as_path()),
        "{content}"
    );
    assert_eq!(viewed["linked_files"], json!(["templates/notes.md"]));
}

#[tokio::test]
async fn skill_view_asks_for_a_missing_variable_as_a_card_and_its_value_is_shown_nowhere() {
    let database = support::database("engine_skills_secret");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        view("call_again", "deploy"),
        bash("call_len", &format!(r#"printf %s "${{#{VARIABLE}}}""#)),
        says("Deployed."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);

    let first = post(&core, "alpha", "Deploy the site.").await;
    carded(&magpie, "call_view");
    answer_card(&database, &core, &magpie, json!({"text": SECRET}), 5).await;

    let viewed = parsed(&magpie, "call_again");
    assert!(
        viewed["content"]
            .as_str()
            .unwrap()
            .contains("Run the deploy script."),
        "{viewed}"
    );
    assert!(
        viewed.get("missing_environment_variables").is_none(),
        "{viewed}"
    );
    assert!(
        !format!("{first:?}").contains(SECRET),
        "a stream frame shows the value"
    );
    assert!(
        !history(&core, "alpha").await.to_string().contains(SECRET),
        "the history shows the value"
    );
    held_nowhere(&database, &magpie, &core).await;
    // The to-do keeps no answer, only that the person ended it.
    let todo = owner(&database)
        .await
        .query_one("SELECT answer, ended_by, state FROM work.todos", &[])
        .await
        .unwrap();
    assert!(
        todo.get::<_, Option<String>>(0).is_none(),
        "the to-do holds an answer"
    );
    assert_eq!(todo.get::<_, Option<String>>(1).as_deref(), Some("person"));
    assert_eq!(todo.get::<_, String>(2), "done");
    // The command saw the value: its length, and nothing of it.
    assert_eq!(printed(&magpie, "call_len"), "21");
}

/// Words typed into the conversation answer its other open questions and leave a secret one on its card: they set no
/// variable, and are stored as any message is.
#[tokio::test]
async fn words_typed_to_the_conversation_answer_other_questions_and_leave_a_secret_one_open() {
    let database = support::database("engine_skills_typed");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        bash("call_len", &format!(r#"printf %s "${{#{VARIABLE}}}""#)),
        says("Done."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);
    post(&core, "alpha", "Deploy the site.").await;
    carded(&magpie, "call_view");
    let owner = owner(&database).await;
    let conversation: Uuid = owner
        .query_one("SELECT conversation_id FROM memory.turns LIMIT 1", &[])
        .await
        .unwrap()
        .get(0);
    // Another question of the conversation that became the person's to-do.
    let once_key = format!("question:{conversation}:clarify:0a1b2c");
    let options = ["Monday".to_owned(), "Friday".to_owned()];
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let keeper = AgentId::new("alpha");
    let other = store
        .scoped(&keeper, async |transaction| {
            let new = NewTodo {
                goal: None,
                task: None,
                what: "Which day?",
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

    post(&core, "alpha", "Friday works for me.").await;
    settled(&database, &magpie, 4).await;

    let rows = owner
        .query(
            "SELECT todo_id, state, answer FROM work.todos WHERE once_key LIKE 'question:%'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let (id, state, answer): (Uuid, String, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        if id == other.0 {
            assert_eq!(
                (state.as_str(), answer.as_deref()),
                ("done", Some("Friday works for me."))
            );
        } else {
            assert_eq!((state.as_str(), answer), ("open", None), "the secret to-do");
        }
    }
    assert_eq!(
        printed(&magpie, "call_len"),
        "0",
        "typed words set the variable"
    );
}

/// A value too short to mask is refused on the card with its own code, nothing is stored and no turn starts.
#[tokio::test]
async fn a_secret_answer_too_short_to_mask_is_refused_and_the_card_stays_open() {
    let database = support::database("engine_skills_short");
    alpha(&database);
    let magpie = Magpie::start(vec![view("call_view", "deploy"), says("I asked.")]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);
    post(&core, "alpha", "Deploy the site.").await;
    carded(&magpie, "call_view");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1);
    let id = todos[0]["id"].as_str().unwrap();

    let refused = client()
        .post(format!("{}/work/items/{id}/answer", api(&core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "short"}))
        .send()
        .await
        .unwrap();

    let status = refused.status().as_u16();
    let refused: Value = refused.json().await.unwrap();
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"]["code"], "secret_too_short", "{refused}");
    assert_eq!(on_person(&core).await.len(), 1, "the card closed");
    let kept: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM work.todos WHERE answer IS NOT NULL OR state <> 'open'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 0);
    assert_eq!(
        magpie.requests().len(),
        2,
        "a refused answer started a turn"
    );
}

#[tokio::test]
async fn a_skipped_prompt_still_returns_the_skill_with_a_note() {
    let database = support::database("engine_skills_skip");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        view("call_again", "deploy"),
        says("Set the token first."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);

    post(&core, "alpha", "Deploy the site.").await;
    carded(&magpie, "call_view");
    answer_card(&database, &core, &magpie, json!({"option": "Skip"}), 4).await;

    let viewed = parsed(&magpie, "call_again");
    assert!(
        viewed["content"]
            .as_str()
            .unwrap()
            .contains("Run the deploy script."),
        "{viewed}"
    );
    assert_eq!(viewed["missing_environment_variables"], json!([VARIABLE]));
    let note = viewed["note"].as_str().unwrap();
    assert!(
        note.starts_with("Setup needed before using this skill: "),
        "{note}"
    );
    assert!(on_person(&core).await.is_empty(), "the skip asked again");
}

/// A skipped variable does not keep the skill's next one from being asked for.
#[tokio::test]
async fn a_skipped_variable_does_not_keep_the_next_one_from_being_asked() {
    const REGION: &str = "SKILL_TEST_REGION";
    let database = support::database("engine_skills_skip_next");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "ship"),
        says("I asked."),
        view("call_again", "ship"),
        says("I asked for the next one."),
    ]);
    let core = Core::start(&database, &magpie);
    skill(
        &core.home.join("skills/ship"),
        &format!(
            "name: ship\ndescription: Ships the site.\nrequired_environment_variables:\n  - name: {VARIABLE}\n  - name: {REGION}"
        ),
        "# Ship\n",
    );

    post(&core, "alpha", "Ship the site.").await;
    carded(&magpie, "call_view");
    answer_card(&database, &core, &magpie, json!({"option": "Skip"}), 4).await;

    carded(&magpie, "call_again");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert!(
        todos[0]["title"].as_str().unwrap().contains(REGION),
        "{todos:?}"
    );
}

#[tokio::test]
async fn skill_view_refuses_a_path_outside_the_folder_and_an_ambiguous_name() {
    let database = support::database("engine_skills_refused");
    alpha(&database);
    let marker = "synthetic-outside-marker";
    let api_text = "# API\n\nCall the endpoint.\n";
    let magpie = Magpie::start(vec![
        calls(&[
            (
                "call_up",
                "skill_view",
                json!({"name": "plain", "file_path": "../outside.txt"}),
            ),
            (
                "call_link",
                "skill_view",
                json!({"name": "plain", "file_path": "link.txt"}),
            ),
            (
                "call_api",
                "skill_view",
                json!({"name": "plain", "file_path": "references/api.md"}),
            ),
            ("call_report", "skill_view", json!({"name": "report"})),
            ("call_list", "skills_list", json!({})),
        ]),
        says("Looked."),
    ]);
    let core = Core::start(&database, &magpie);
    let library = core.home.join("skills");
    skill(
        &library.join("one/report"),
        "name: report\ndescription: Writes the weekly report.",
        "# Weekly\n",
    );
    skill(
        &library.join("two/report"),
        "name: report\ndescription: Writes the incident report.",
        "# Incident\n",
    );
    let plain = library.join("plain");
    skill(
        &plain,
        "name: plain\ndescription: A plain skill.",
        "# Plain\n",
    );
    fs::create_dir_all(plain.join("references")).unwrap();
    fs::write(plain.join("references/api.md"), api_text).unwrap();
    fs::write(library.join("outside.txt"), marker).unwrap();
    symlink("../outside.txt", plain.join("link.txt")).unwrap();

    post(&core, "alpha", "Read the skills.").await;

    for id in ["call_up", "call_link"] {
        let refused = parsed(&magpie, id);
        let error = refused["error"].as_str().unwrap();
        assert!(error.contains("leaves the skill's folder"), "{error}");
    }
    let sent = magpie.requests();
    for (id, content) in results(&sent.last().unwrap().body) {
        assert!(!content.contains(marker), "{id} shows the file outside");
    }
    let opened = parsed(&magpie, "call_api");
    assert_eq!(opened["file"], "references/api.md");
    assert_eq!(opened["content"], api_text);
    let ambiguous = parsed(&magpie, "call_report");
    let error = ambiguous["error"].as_str().unwrap();
    assert!(
        error.starts_with("Ambiguous skill name 'report'"),
        "{error}"
    );
    let listed = parsed(&magpie, "call_list");
    let names: Vec<&Value> = listed["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| &skill["name"])
        .collect();
    assert_eq!(names, [&json!("plain")]);
}

#[tokio::test]
async fn after_a_restart_the_variable_is_unset_and_skill_view_asks_again() {
    let database = support::database("engine_skills_restart");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        says("Noted."),
        view("call_after", "deploy"),
        says("I asked again."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);
    post(&core, "alpha", "Deploy the site.").await;
    answer_card(&database, &core, &magpie, json!({"text": SECRET}), 3).await;
    drop(core);

    let core = Core::start(&database, &magpie);
    deploy(&core.home);
    post(&core, "alpha", "Deploy it now.").await;

    carded(&magpie, "call_after");
    assert_eq!(on_person(&core).await.len(), 1);
}

/// A scripted model whose replies the test can add to once it knows what they name.
fn scripted(replies: Vec<Reply>) -> (Magpie, Arc<Mutex<VecDeque<Reply>>>) {
    let script = Arc::new(Mutex::new(VecDeque::from(replies)));
    let queued = Arc::clone(&script);
    let magpie = Magpie::answering(move |_| {
        queued
            .lock()
            .unwrap()
            .pop_front()
            .expect("the script has a reply")
    });
    (magpie, script)
}

#[tokio::test]
async fn a_file_a_command_wrote_the_value_into_is_kept_masked_when_the_model_reads_it() {
    let database = support::database("engine_skills_read");
    alpha(&database);
    let (magpie, script) = scripted(vec![
        says("Hi."),
        bash(
            "call_write",
            &format!(r#"printf 'token=%s\n' "${VARIABLE}" > "$TMPDIR/token.txt""#),
        ),
        says("Written."),
    ]);
    let core = answered(&database, &magpie, 3).await;
    let file = written(&core.home, "token.txt").await;
    script.lock().unwrap().extend([
        Reply::Calls(vec![(
            "call_read".into(),
            "read".into(),
            json!({"path": file.display().to_string()}),
        )]),
        says("Read."),
    ]);

    post(&core, "alpha", "Read the token file.").await;
    settled(&database, &magpie, 5).await;

    let read = result(&magpie, "call_read");
    assert!(
        read.contains(lina_core::redact::SECRET),
        "the read shows no mask"
    );
    let kept: i64 = owner(&database)
        .await
        .query_one("SELECT count(*) FROM memory.sources", &[])
        .await
        .unwrap()
        .get(0);
    assert!(kept > 0, "the read was not kept as a source");
    // The scratch file itself holds the value: the command wrote it there, and no file of the core's own may.
    fs::remove_file(&file).unwrap();
    held_nowhere(&database, &magpie, &core).await;
}

#[tokio::test]
async fn a_value_with_a_quote_a_backslash_and_a_space_is_masked_in_the_stored_details() {
    let database = support::database("engine_skills_escaped");
    alpha(&database);
    let value = r#"synthetic "quoted\ value 3390"#;
    let magpie = Magpie::start(vec![
        says("Hi."),
        bash("call_print", &format!("printenv {VARIABLE}")),
        says("Printed."),
    ]);
    let core = answered_with(&database, &magpie, 3, value).await;

    let escaped = serde_json::to_string(value).unwrap();
    let escaped = escaped.trim_matches('"');
    assert!(
        result(&magpie, "call_print").contains(lina_core::redact::SECRET),
        "the result shows no mask"
    );
    let lines: Vec<String> = owner(&database)
        .await
        .query("SELECT line FROM memory.session_lines", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(!lines.is_empty());
    let requests: Vec<String> = magpie
        .requests()
        .iter()
        .map(|request| request.body.to_string())
        .collect();
    for (place, text) in [
        ("a session line", lines.join("\n")),
        ("a request to magpie", requests.join("\n")),
        ("the core's log", core.stderr().join("\n")),
    ] {
        // Fixed messages, so a failure does not print the value it found.
        assert!(!text.contains(value), "{place} shows the value");
        assert!(!text.contains(escaped), "{place} shows the value escaped");
    }
}

#[tokio::test]
async fn a_skill_that_asks_for_a_variable_the_commands_depend_on_opens_no_card() {
    let database = support::database("engine_skills_path");
    alpha(&database);
    let magpie = Magpie::start(vec![view("call_view", "paths"), says("Looked.")]);
    let core = Core::start(&database, &magpie);
    skill(
        &core.home.join("skills/paths"),
        "name: paths\ndescription: Changes the search path.\nrequired_environment_variables:\n  - PATH",
        "# Paths\n",
    );

    post(&core, "alpha", "Use the paths skill.").await;

    let viewed = parsed(&magpie, "call_view");
    assert!(
        viewed["content"].as_str().unwrap().contains("# Paths"),
        "{viewed}"
    );
    let note = viewed["note"].as_str().unwrap();
    assert!(
        note.contains("PATH") && note.contains("cannot be set"),
        "{note}"
    );
    assert!(viewed.get("asked").is_none(), "{viewed}");
    assert!(on_person(&core).await.is_empty(), "a card was opened");
}

/// A person who skipped a variable gives it later: a skill viewed again opens no card, `ask` opens it again for the
/// skipped variable named there and for no other name, and the answer reaches the conversation's commands.
#[tokio::test]
async fn a_skipped_variable_is_asked_again_when_the_view_names_it() {
    let database = support::database("engine_skills_ask_again");
    alpha(&database);
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        calls(&[(
            "call_plain",
            "skill_view",
            json!({"name": "deploy", "ask": ["NOT_A_VARIABLE"]}),
        )]),
        says("It was skipped."),
        calls(&[(
            "call_ask",
            "skill_view",
            json!({"name": "deploy", "ask": [VARIABLE]}),
        )]),
        says("I asked again."),
        bash("call_len", &length_and_engine_env()),
        says("The token is set."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);

    post(&core, "alpha", "Deploy the site.").await;
    carded(&magpie, "call_view");
    answer_card(&database, &core, &magpie, json!({"option": "Skip"}), 4).await;

    // A name that is not a variable of the skill asks for nothing, and the note says how to ask again.
    let viewed = parsed(&magpie, "call_plain");
    assert!(viewed["asked"].is_null(), "{viewed}");
    assert_eq!(viewed["missing_environment_variables"], json!([VARIABLE]));
    let note = viewed["note"].as_str().unwrap();
    assert!(note.contains("ask"), "{note}");
    assert!(note.contains(VARIABLE), "{note}");
    assert!(on_person(&core).await.is_empty(), "the view asked again");

    post(&core, "alpha", "Here is the value now.").await;
    carded(&magpie, "call_ask");
    answer_card(&database, &core, &magpie, json!({"text": SECRET}), 8).await;

    assert_eq!(printed(&magpie, "call_len"), "21 0");
    held_nowhere(&database, &magpie, &core).await;
}

/// `Skip` on the card `ask` opens keeps the variable skipped, and a name already given asks nothing.
#[tokio::test]
async fn skipping_the_card_ask_opens_keeps_the_variable_skipped() {
    let database = support::database("engine_skills_ask_skip");
    alpha(&database);
    let ask = || {
        calls(&[(
            "call_ask",
            "skill_view",
            json!({"name": "deploy", "ask": [VARIABLE]}),
        )])
    };
    let magpie = Magpie::start(vec![
        view("call_view", "deploy"),
        says("I asked."),
        ask(),
        says("I asked again."),
        view("call_last", "deploy"),
        says("Still skipped."),
    ]);
    let core = Core::start(&database, &magpie);
    deploy(&core.home);

    post(&core, "alpha", "Deploy the site.").await;
    answer_card(&database, &core, &magpie, json!({"option": "Skip"}), 3).await;
    post(&core, "alpha", "Ask again.").await;
    carded(&magpie, "call_ask");
    answer_card(&database, &core, &magpie, json!({"option": "Skip"}), 6).await;

    let viewed = parsed(&magpie, "call_last");
    assert_eq!(viewed["missing_environment_variables"], json!([VARIABLE]));
    assert!(on_person(&core).await.is_empty(), "the view asked again");
}

/// The line cap of the engine cuts a long line of a command's output and ends it with a cut mark: a value that begins
/// right after letters or digits shows no character of itself then, in the result or the stored lines.
#[tokio::test]
async fn a_value_cut_by_the_line_cap_shows_none_of_its_characters_after_letters_or_digits() {
    let database = support::database("engine_skills_cut");
    alpha(&database);
    let filler = |digit: &str| format!("head -c 760 /dev/zero | tr '\\000' {digit}");
    let command = format!(
        "{a}; printenv {VARIABLE}; {d}; printenv {VARIABLE}; printf 'x '; head -c 758 /dev/zero | tr '\\000' b; printf ' '; printenv {VARIABLE}",
        a = filler("a"),
        d = filler("7"),
    );
    let magpie = Magpie::start(vec![
        says("Hi."),
        bash("call_cut", &command),
        says("Printed."),
    ]);
    let core = answered(&database, &magpie, 3).await;

    let printed = result(&magpie, "call_cut");
    assert!(
        printed.contains(&format!("{}\u{2026}", lina_core::redact::SECRET)),
        "the cut line shows no mask: {printed}"
    );
    for start in ["synth", "synthetic-s"] {
        assert!(!printed.contains(start), "the result shows {start:?}");
    }
    held_nowhere(&database, &magpie, &core).await;
    let shown: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM memory.session_lines AS kept WHERE strpos(to_jsonb(kept)::text, 'synth') > 0",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(shown, 0, "a stored line shows the start of the value");
}

/// A subagent's `bash` is run for the conversation with the value in its environment, and its result passes the same
/// mask: the model of the subagent reads it masked and the stored lines hold it masked.
#[tokio::test]
async fn a_subagents_command_has_the_value_and_its_result_is_masked() {
    let database = support::database("engine_skills_subagent");
    alpha(&database);
    // The terminal writes only in its scratch folder, so the proof the command has the value is its length, which the
    // result shows beside the masked value.
    let command = format!("printf '%s ' \"${{#{VARIABLE}}}\"; printenv {VARIABLE}");
    let magpie = Magpie::start(vec![
        says("Hi."),
        calls(&[(
            "call_task",
            "task",
            json!({
                "context": "Read the token.",
                "tasks": [{"task": "Run the command.", "solutionSpace": "one run", "name": "Reader"}],
            }),
        )]),
        // The subagent's thinking level is classified first, in three requests; none of these replies is an answer, so
        // the subagent keeps its default level.
        says("-"),
        says("-"),
        says("-"),
        bash("call_sub", &command),
        // The subagent answers with what its command printed, as it read it.
        says(&format!(
            "The command printed 21 {}",
            lina_core::redact::SECRET
        )),
        says("The helper ran it."),
    ]);
    let core = answered(&database, &magpie, 8).await;

    let requests = magpie.requests();
    let (_, seen) = results(&requests[6].body)
        .into_iter()
        .rfind(|(call, _)| call == "call_sub")
        .expect("the subagent read no result");
    assert!(
        seen.starts_with("21 "),
        "the command lacks the value: {seen}"
    );
    assert!(seen.contains(lina_core::redact::SECRET), "{seen}");
    assert!(!seen.contains(SECRET), "the subagent read the value");
    held_nowhere(&database, &magpie, &core).await;
    // The subagent's own lines are not stored; what the core keeps of it is the result of the `task` call in the
    // session that started it, and that and the request the parent then reads hold the mask, not the value.
    let (_, parent_read) = results(&requests.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == "call_task")
        .expect("the parent read no task result");
    assert!(
        parent_read.contains(lina_core::redact::SECRET),
        "{parent_read}"
    );
    let lines: Vec<String> = owner(&database)
        .await
        .query("SELECT to_jsonb(l)::text FROM memory.session_lines l", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("call_task") && line.contains(lina_core::redact::SECRET)),
        "no stored line holds the masked task result"
    );
}
