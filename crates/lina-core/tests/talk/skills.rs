//! Skills in a turn on the engine (lina#1216): each conversation is told its skills once, each with the path of its
//! SKILL.md, and the model loads one with `read`.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self};
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, FailingTool, Failure, FailureKind};
use serde_json::{Value, json};

use super::{alpha, events, history, home, post, results, said, text_of};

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

/// The "[LINA skills]" notes of a request, in order. A turn on the engine puts a note before the message that opens
/// it, ahead of the line that names who opened the turn.
fn notes(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message["role"] == "user")
        .filter_map(|message| {
            let text = text_of(message);
            let note = &text[text.find("[LINA skills]")?..];
            Some(note[..note.find("\n\n[LINA app]").unwrap_or(note.len())].to_owned())
        })
        .collect()
}

/// The note's line of this skill: its name, its description and the absolute path of its SKILL.md.
fn line(name: &str, description: &str, folder: &Path) -> String {
    let file = fs::canonicalize(folder).unwrap().join("SKILL.md");
    format!("- {name}: {description} ({})", file.display())
}

#[tokio::test]
async fn the_model_reads_the_skill_its_note_names() {
    let database = support::database("talk_skills_read");
    alpha(&database);
    let home = home("talk_skills_read");
    let folder = home.join("skills/notes/meeting-notes");
    skill(
        &folder,
        "name: meeting-notes\ndescription: Writes meeting notes.",
        "# Meeting notes\n\nFill in the template.\n",
    );
    let file = fs::canonicalize(&folder).unwrap().join("SKILL.md");
    let magpie = Magpie::start(vec![
        calls(&[("call_read", "read", json!({"path": file}))]),
        answers("Notes are ready."),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Take notes of the meeting.").await;

    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let told = notes(sent[0].body["messages"].as_array().unwrap());
    let said = line("meeting-notes", "Writes meeting notes.", &folder);
    assert!(told[0].lines().any(|line| line == said), "{told:?}");
    let read = results(&sent[1].body);
    assert!(
        matches!(&read[..], [(call, text)] if call == "call_read" && text.contains("Fill in the template.")),
        "{read:?}"
    );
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
        line(
            "release-notes",
            "Drafts release notes.",
            &core.home.join("skills/writing/release-notes"),
        ),
        line(
            "standup",
            "Runs the daily standup.",
            &core.home.join("profiles/alpha/skills/standup"),
        ),
    ];

    post(&core, "alpha", "Hello.").await;
    skill(
        &core.home.join("skills/triage"),
        "name: triage\ndescription: Sorts new issues.",
        "# Triage\n",
    );
    let third_line = line(
        "triage",
        "Sorts new issues.",
        &core.home.join("skills/triage"),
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
    for line in &first_lines {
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
    for line in &first_lines {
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
async fn a_persons_turn_holds_only_their_message_when_a_kept_machine_has_a_failing_tool() {
    let database = support::database("talk_machines_note");
    alpha(&database);
    let magpie = Magpie::start(vec![answers("One.")]);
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

    let sent = magpie.requests();
    assert_eq!(sent.len(), 1);
    let messages = sent[0].body["messages"].as_array().unwrap();
    let person: Vec<String> = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .map(text_of)
        .collect();
    assert_eq!(person.len(), 1, "{messages:?}");
    assert!(person[0].contains("Hello."), "{person:?}");
    assert!(
        messages
            .iter()
            .all(|message| !text_of(message).contains("[LINA machines]")),
        "{messages:?}"
    );
}
