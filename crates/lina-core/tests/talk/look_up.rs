//! The cognition side and the conversation meet (lina#1734): a page file about the person in the brain repository is
//! indexed, and a new conversation's turn finds its line with `search`, from a prompt that holds no empty slot.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::brain::git;
use super::{owner, post, results};

const LINE: &str = "주인은 화요일마다 도예 공방에 다닌다.";

/// A throwaway forge whose brain repository holds one commit of one page about the person, [`LINE`] on its timeline.
fn forge() -> PathBuf {
    let forge = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("talk-look-up");
    let _ = fs::remove_dir_all(&forge);
    let work = forge.join("work");
    fs::create_dir_all(&work).unwrap();
    let brain = forge.join("brain.git");
    let brain = brain.to_str().unwrap();
    git(
        &forge,
        &["init", "--quiet", "--bare", "--initial-branch=main", brain],
    );
    git(&work, &["init", "--quiet", "--initial-branch=main"]);
    let page = format!(
        "---\ntype: person\ntitle: 주인\n---\n이 사람의 페이지.\n\n---\n\n## Timeline\n\n- 2026-11-30: {LINE}\n"
    );
    fs::write(work.join("주인.md"), page).unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "--quiet", "-m", "page"]);
    git(&work, &["push", "--quiet", brain, "main"]);
    forge
}

#[tokio::test]
async fn a_new_conversation_finds_the_line_of_a_page_file_with_search_from_a_prompt_with_no_empty_slot()
 {
    const ANSWER: &str = "화요일마다 도예 공방에 다니시네요.";
    let database = support::database("talk_look_up");
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let url = format!("file://{}/{{repo}}.git", forge().display());
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_search".into(),
            "search".into(),
            json!({"query": "도예"}),
        )]),
        Reply::Stream(vec![ANSWER.into()], None),
    ]);
    let core = Core::launch(&database, &magpie, &[], &["--forge", &url]);
    let owner = owner(&database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while owner
        .query_one(
            "SELECT count(*) FROM brain.lines WHERE in_file AND text = $1",
            &[&LINE],
        )
        .await
        .unwrap()
        .get::<_, i64>(0)
        == 0
    {
        assert!(Instant::now() < deadline, "the index stored no line");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    post(&core, "a", "저에 대해 아는 게 있나요?").await;

    let requests = magpie.requests();
    let system = requests[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(!system.contains(['{', '}']), "{system}");
    // The headings and names of the empty templates; the card rules use the word "slot" for a card's own fields.
    for slot in [
        "# Persona",
        "# Fixed rules",
        "# Live context",
        "persona slot",
        "rules slot",
        "context slot",
    ] {
        assert!(!system.contains(slot), "{slot:?} in {system}");
    }
    let found = results(&requests[1].body);
    let [(_, found)] = &found[..] else {
        panic!("{found:?}");
    };
    assert!(found.contains(LINE), "{found}");
    let replies: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.messages
            WHERE agent_id = 'a' AND role = 'assistant' AND content = $1",
            &[&ANSWER],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(replies, 1);
}
