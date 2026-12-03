//! skills_list and skill_view (lina#1216): the model finds a skill and reads it, a variable the skill needs is asked of
//! the person and kept only in the conversation's terminal, a path out of the skill's folder and a name two skills share
//! are refused, and each conversation is told its skills once.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Duration;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, FailingTool, Failure, FailureKind};
use serde_json::{Value, json};

use super::{
    alpha, client, data, events, frames, history, owner, post, read, results, said, send, states,
    stored,
};

/// The value the person gives for the deploy token; nothing but the conversation's terminal may ever hold it.
const SECRET: &str = "synthetic-secret-8841";

/// Writes the skill `folder`/SKILL.md with this frontmatter and body.
fn skill(folder: &Path, frontmatter: &str, body: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\n{frontmatter}\n---\n{body}"),
    )
    .unwrap();
}

/// The model's reply that makes these calls, `(id, name, arguments)`.
fn calls(calls: &[(&str, &str, Value)]) -> Reply {
    Reply::Calls(
        calls
            .iter()
            .map(|(id, name, arguments)| ((*id).to_owned(), (*name).to_owned(), arguments.clone()))
            .collect(),
    )
}

fn answers(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

/// The result of the call `id` in the last request to magpie, parsed.
fn result(magpie: &Magpie, id: &str) -> Value {
    let sent = magpie.requests();
    let (_, content) = results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&content).unwrap()
}

#[tokio::test]
async fn the_model_lists_skills_then_views_one() {
    let database = support::database("talk_skills_view");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(&[("call_list", "skills_list", json!({}))]),
        calls(&[("call_view", "skill_view", json!({"name": "meeting-notes"}))]),
        answers("Notes are ready."),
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

    let frames = post(&core, "alpha", "Take notes of the meeting.").await;

    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    let listed = result(&magpie, "call_list");
    assert!(
        listed["skills"]
            .as_array()
            .unwrap()
            .contains(&json!({"name": "meeting-notes", "description": "Writes meeting notes."})),
        "{listed}"
    );
    let viewed = result(&magpie, "call_view");
    assert_eq!(viewed["name"], "meeting-notes");
    let content = viewed["content"].as_str().unwrap();
    assert!(content.contains("# Meeting notes"), "{content}");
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
    assert_eq!(
        states(&database).await,
        [
            ("call_list".to_owned(), "done".to_owned()),
            ("call_view".to_owned(), "done".to_owned()),
        ]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["complete"]);
    let last = messages.last().unwrap();
    assert_eq!(
        (last.0.as_str(), last.1.as_str()),
        ("assistant", "Notes are ready.")
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.1 == "Notes are ready.")
            .count(),
        1
    );
}

/// Starts a core whose library holds `deploy`, a skill that needs LINA_TEST_SKILL_TOKEN, which is unset; posts a
/// message, waits for the question the model's view of `deploy` (call `call_view`) asks, and answers it with `answer`.
/// The core, the question, and the whole stream.
async fn answered(database: &Database, magpie: &Magpie, answer: &str) -> (Core, Value, String) {
    let core = Core::start(database, magpie);
    skill(
        &core.home.join("skills/deploy"),
        "name: deploy\ndescription: Deploys the site.\nrequired_environment_variables:\n  - name: LINA_TEST_SKILL_TOKEN\n    prompt: The deploy token",
        "# Deploy\n\nRun the deploy script.\n",
    );
    let mut stream = send(&core, "alpha", "Deploy the site.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("clarify.request")).await;
    let asked = frames(&body);
    let question = data(&asked, "clarify.request")[0].clone();
    // The call is stored before it runs, so it is staged while its question waits.
    assert!(
        states(database)
            .await
            .contains(&("call_view".to_owned(), "staged".to_owned()))
    );
    let api = core.agents.strip_suffix("/agents").unwrap();
    let id = question["request_id"].as_str().unwrap();
    let posted = client()
        .post(format!("{api}/clarify/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"answer": answer}))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 200);
    read(&mut stream, &mut body, None).await;
    let events = events(&frames(&body)).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    (core, question, body)
}

#[tokio::test]
async fn skill_view_asks_for_a_missing_variable_and_its_value_is_shown_nowhere() {
    let database = support::database("talk_skills_secret");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(&[("call_view", "skill_view", json!({"name": "deploy"}))]),
        calls(&[(
            "call_len",
            "terminal",
            json!({"command": r#"printf %s "${#LINA_TEST_SKILL_TOKEN}""#}),
        )]),
        answers("Deployed."),
    ]);

    let (core, question, body) = answered(&database, &magpie, SECRET).await;

    let asked = question["question"].as_str().unwrap();
    assert!(asked.contains("LINA_TEST_SKILL_TOKEN"), "{asked}");
    assert_eq!(question["choices"], json!(["Skip"]));
    let viewed = result(&magpie, "call_view");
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
    // The value's length: the command saw it, and printed nothing of it.
    assert_eq!(result(&magpie, "call_len")["output"], "21");
    let sent: Vec<String> = magpie
        .requests()
        .iter()
        .map(|request| request.body.to_string())
        .collect();
    let logged = core.stderr().join("\n");
    for (place, text) in [
        ("the stream", body.as_str()),
        ("a request to magpie", &sent.join("\n")),
        ("the core's stderr", logged.as_str()),
    ] {
        // A fixed message, so a failure does not print the value it found.
        assert!(!text.contains(SECRET), "{place} shows the value");
    }
    let owner = owner(&database).await;
    for table in ["memory.messages", "memory.tool_calls", "memory.turns"] {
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
}

#[tokio::test]
async fn a_skipped_prompt_still_returns_the_skill_with_a_note() {
    let database = support::database("talk_skills_skip");
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(&[("call_view", "skill_view", json!({"name": "deploy"}))]),
        answers("Set the token first."),
    ]);

    answered(&database, &magpie, "Skip").await;

    let viewed = result(&magpie, "call_view");
    assert!(
        viewed["content"]
            .as_str()
            .unwrap()
            .contains("Run the deploy script."),
        "{viewed}"
    );
    assert_eq!(
        viewed["missing_environment_variables"],
        json!(["LINA_TEST_SKILL_TOKEN"])
    );
    let note = viewed["note"].as_str().unwrap();
    assert!(
        note.starts_with("Setup needed before using this skill: "),
        "{note}"
    );
    assert!(note.contains("LINA_TEST_SKILL_TOKEN"), "{note}");
}

#[tokio::test]
async fn skill_view_refuses_a_path_outside_the_folder_and_an_ambiguous_name() {
    let database = support::database("talk_skills_refused");
    alpha(&database);
    let marker = "synthetic-outside-marker";
    let api = "# API\n\nCall the endpoint.\n";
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
        answers("Looked."),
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
    fs::write(plain.join("references/api.md"), api).unwrap();
    fs::write(library.join("outside.txt"), marker).unwrap();
    symlink("../outside.txt", plain.join("link.txt")).unwrap();

    post(&core, "alpha", "Read the skills.").await;

    for id in ["call_up", "call_link"] {
        let refused = result(&magpie, id);
        let error = refused["error"].as_str().unwrap();
        assert!(error.contains("leaves the skill's folder"), "{error}");
    }
    let sent = magpie.requests();
    for (id, content) in results(&sent.last().unwrap().body) {
        assert!(!content.contains(marker), "{id} shows the file outside");
    }
    let opened = result(&magpie, "call_api");
    assert_eq!(opened["file"], "references/api.md");
    assert_eq!(opened["content"], api);
    let ambiguous = result(&magpie, "call_report");
    let error = ambiguous["error"].as_str().unwrap();
    assert!(
        error.starts_with("Ambiguous skill name 'report'"),
        "{error}"
    );
    let listed = result(&magpie, "call_list");
    let names: Vec<&Value> = listed["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| &skill["name"])
        .collect();
    assert_eq!(names, [&json!("plain")]);
}

/// The "[LINA skills]" notes of a request, in order.
fn notes(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .filter(|message| message["role"] == "user")
        .filter_map(|message| message["content"].as_str())
        .filter(|content| content.starts_with("[LINA skills]"))
        .collect()
}

#[tokio::test]
async fn the_first_request_lists_the_skills_and_a_skill_added_later_is_told_once() {
    let database = support::database("talk_skills_note");
    alpha(&database);
    let magpie = Magpie::start(vec![answers("One."), answers("Two."), answers("Three.")]);
    let core = Core::start(&database, &magpie);
    skill(
        &core.home.join("skills/writing/release-notes"),
        "name: release-notes\ndescription: Drafts release notes.",
        "# Release notes\n",
    );
    skill(
        &core.home.join("profiles/alpha/skills/standup"),
        "name: standup\ndescription: Runs the daily standup.",
        "# Standup\n",
    );
    let first_lines = [
        "- release-notes: Drafts release notes.",
        "- standup: Runs the daily standup.",
    ];
    let third_line = "- triage: Sorts new issues.";

    post(&core, "alpha", "Hello.").await;
    skill(
        &core.home.join("skills/triage"),
        "name: triage\ndescription: Sorts new issues.",
        "# Triage\n",
    );
    post(&core, "alpha", "Again.").await;
    post(&core, "alpha", "Once more.").await;

    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 3);
    let told = notes(&sent[0]);
    assert_eq!(told.len(), 1, "{told:?}");
    for line in first_lines {
        assert!(
            told[0].lines().any(|said| said == line),
            "{line} in {told:?}"
        );
    }
    assert_eq!(sent[1][0], sent[0][0]);
    assert_eq!(sent[1][..sent[0].len()], sent[0][..]);
    assert_eq!(notes(&sent[1]).len(), 2);
    let added = notes(&sent[1][sent[0].len()..]);
    assert_eq!(added.len(), 1, "{added:?}");
    assert!(added[0].lines().any(|said| said == third_line), "{added:?}");
    for line in first_lines {
        assert!(
            !added[0].lines().any(|said| said == line),
            "{line} in {added:?}"
        );
    }
    assert_eq!(notes(&sent[2]).len(), 2);
    let history = history(&core, "alpha").await;
    for (_, _, content) in said(&history) {
        assert!(
            !content
                .as_str()
                .unwrap_or_default()
                .contains("[LINA skills]"),
            "{content}"
        );
    }
}

#[tokio::test]
async fn a_failing_tool_on_a_kept_machine_is_told_to_the_model_once() {
    let database = support::database("talk_machines_note");
    alpha(&database);
    let magpie = Magpie::start(vec![answers("One."), answers("Two.")]);
    let core = Core::start(&database, &magpie);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            let valid = Duration::from_secs(60);
            let machine = work::machine_invite(transaction, "box", &keeper, "code", valid).await?;
            let failing = FailingTool {
                tool: "claude".to_owned(),
                failure: Failure {
                    kind: FailureKind::NoToken,
                    exit_code: Some(1),
                    tail: "not signed in".to_owned(),
                },
            };
            work::machine_tools(transaction, machine, &[failing]).await
        })
        .await
        .unwrap();

    post(&core, "alpha", "Hello.").await;
    post(&core, "alpha", "Again.").await;

    let sent = magpie.requests();
    let told: Vec<&str> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .filter(|content| content.starts_with("[LINA machines]"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    let line = "- claude on box: no_token, exit 1, since 2";
    assert!(
        told[0]
            .lines()
            .any(|said| said.starts_with(line) && said.ends_with('Z')),
        "{told:?}"
    );
    let history = history(&core, "alpha").await;
    assert!(
        !history.to_string().contains("[LINA machines]"),
        "{history}"
    );
}
