//! What patch of the old loop holds that an edit on the engine does not yet.

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use crate::{alpha, events, folders, held, hold, owner, post, results};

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

/// A call stored before it runs (lina#TBD-call-row-before-run): on the engine the edit runs while its row waits. The edit itself
/// holds on the engine: engine_talk's patch::an_edit_changes_the_file_it_names.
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
