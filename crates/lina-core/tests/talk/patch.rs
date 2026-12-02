//! What patch changes, what it refuses, and the checkpoint taken before its first write.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};
use serde_json::{Value, json};

use super::{alpha, events, held, hold, owner, post, results, workdir};

/// A fresh Git working folder and LINA home of this test, with alpha working in the folder.
pub fn folders(database: &Database, name: &str) -> (PathBuf, PathBuf) {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let home = target.join(format!("{name}_home"));
    let _ = fs::remove_dir_all(target.join(name));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let workdir = workdir(database, name);
    git(&workdir, &["init", "--quiet"]);
    (workdir, home)
}

fn git(workdir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(workdir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn patch(id: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), "patch".to_owned(), arguments)])
}

/// The result of the one call the model's second request carries.
fn result(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    assert_eq!(results.len(), 1);
    serde_json::from_str(&results[0].1).unwrap()
}

#[tokio::test]
async fn a_replace_edits_the_file_once_after_its_call_row_is_stored() {
    let database = support::database("talk_patch_replace");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_patch_replace");
    let file = workdir.join("notes.txt");
    fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let magpie = Magpie::start(vec![
        patch(
            "call_patch",
            json!({"path": "notes.txt", "old_string": "two", "new_string": "2"}),
        ),
        Reply::Stream(vec!["Edited.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    // The insert of the call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Edit the notes."), async {
        held(&owner).await;
        assert_eq!(fs::read_to_string(&file).unwrap(), "one\ntwo\nthree\n");
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
    });

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "one\n2\nthree\n");
    let result = result(&magpie);
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["replacements"], 1);
    assert_eq!(result["files_modified"], json!([file.to_str().unwrap()]));
}

#[tokio::test]
async fn a_patch_over_two_files_changes_both_in_one_call() {
    let database = support::database("talk_patch_v4a");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_patch_v4a");
    fs::write(workdir.join("a.txt"), "alpha\nbeta\n").unwrap();
    let text = "*** Begin Patch\n*** Update File: a.txt\n@@\n alpha\n-beta\n+gamma\n\
                *** Add File: sub/b.txt\n+fresh\n*** End Patch";
    let magpie = Magpie::start(vec![
        patch("call_patch", json!({"mode": "patch", "patch": text})),
        Reply::Stream(vec!["Patched.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Patch both.").await;

    assert_eq!(
        events(&frames)
            .iter()
            .filter(|e| e.starts_with("tool."))
            .count(),
        2
    );
    assert_eq!(
        fs::read_to_string(workdir.join("a.txt")).unwrap(),
        "alpha\ngamma\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("sub/b.txt")).unwrap(),
        "fresh\n"
    );
    let result = result(&magpie);
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["files_modified"].as_array().unwrap().len(), 1);
    assert_eq!(result["files_created"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_patch_that_names_a_denied_path_changes_nothing() {
    let database = support::database("talk_patch_denied");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_patch_denied");
    fs::write(workdir.join("a.txt"), "alpha\n").unwrap();
    let denied = home.join(".env");
    let text = format!(
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-alpha\n+changed\n\
         *** Add File: {}\n+SECRET=1\n*** End Patch",
        denied.display()
    );
    let magpie = Magpie::start(vec![
        patch("call_patch", json!({"mode": "patch", "patch": text})),
        Reply::Stream(vec!["Refused.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Patch both.").await;

    assert_eq!(
        fs::read_to_string(workdir.join("a.txt")).unwrap(),
        "alpha\n"
    );
    assert!(!denied.exists());
    let result = result(&magpie);
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("protected system/credential file"),
        "{result}"
    );
}

#[tokio::test]
async fn the_checkpoint_holds_the_files_as_they_were_and_restores_them() {
    let database = support::database("talk_patch_checkpoint");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_patch_checkpoint");
    let file = workdir.join("notes.txt");
    fs::write(&file, "original\n").unwrap();
    let magpie = Magpie::start(vec![
        patch(
            "call_patch",
            json!({"path": "notes.txt", "old_string": "original", "new_string": "edited"}),
        ),
        Reply::Stream(vec!["Edited.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Edit the notes.").await;

    assert_eq!(fs::read_to_string(&file).unwrap(), "edited\n");
    let shadows: Vec<PathBuf> = fs::read_dir(home.join("checkpoints"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(shadows.len(), 1);
    let (shadow, tree) = (shadows[0].to_str().unwrap(), workdir.to_str().unwrap());
    let shown = git(
        &workdir,
        &["--git-dir", shadow, "show", "checkpoint:notes.txt"],
    );
    assert_eq!(shown, "original\n");
    // The command the checkpoint's own documentation gives.
    git(
        &workdir,
        &[
            "--git-dir",
            shadow,
            "--work-tree",
            tree,
            "checkout",
            "checkpoint",
            "--",
            "notes.txt",
        ],
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "original\n");
}
