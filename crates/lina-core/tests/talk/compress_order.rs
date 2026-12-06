//! Compression keeps each request the one before it and its answer (lina#1078): the system message changes only at a
//! compression, the persona in it stays as it was and never reaches the summary refiner, and a core killed while it
//! compresses leaves the conversation's row as it was.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, base, data, events, opening, owner, post, send, stored_prompt};

/// The sentence the refiner's system prompt keeps verbatim.
const PRESERVE: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const SUMMARY: &str = "The first two turns were small talk.";
const PERSONA: &str = "Alpha answers warmly.";
/// Prompt tokens far under 3/4 of the window, and over it.
const SMALL: i64 = 100;
const LARGE: i64 = 3_500;

/// alpha with a window of 4,000 tokens: a compression is due at 3,000 prompt tokens and keeps a tail of 3,000
/// characters.
async fn narrow(database: &Database) -> Client {
    alpha(database);
    let owner = owner(database).await;
    owner
        .execute(
            "UPDATE memory.agents SET context_window = 4000 WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    owner
}

/// An answer of about 1,000 characters that reports these prompt tokens.
fn answer(turn: usize, prompt_tokens: i64) -> Reply {
    Reply::Stream(
        vec![format!("Answer {turn}: {}", "ok".repeat(520))],
        Some(json!({"prompt_tokens": prompt_tokens})),
    )
}

fn is_refine(request: &Request) -> bool {
    request.body["messages"][0]["content"]
        .as_str()
        .is_some_and(|system| system.contains(PRESERVE))
}

/// The conversation's row: its system prompt, summary block, cut and whether the block is stale.
async fn row(owner: &Client) -> (String, Option<String>, Option<i64>, bool) {
    let row = owner
        .query_one(
            "SELECT system_prompt, summary, after_turn, stale FROM memory.conversations",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

/// Over a failed turn, a compression and a restart, each request is the one before it and its answer, but for the one
/// system message change at the compression, which keeps the stored prompt and persona and tells the refiner neither.
#[tokio::test]
async fn only_a_compression_changes_what_the_next_request_starts_with() {
    let database = support::database("talk_compress_order");
    narrow(&database).await;
    // Turn 3 is refused; turn 5's answer makes turn 6 compress before its request.
    let before = Magpie::start(vec![
        answer(1, SMALL),
        answer(2, SMALL),
        Reply::Status(
            400,
            json!({"error": {"message": "upstream down"}}).to_string(),
        ),
        answer(4, SMALL),
        answer(5, LARGE),
        Reply::Stream(vec![SUMMARY.into()], None),
        answer(6, SMALL),
        answer(7, SMALL),
    ]);
    let after = Magpie::start(vec![answer(8, SMALL), answer(9, SMALL)]);

    // Per turn: the owner's stored message, and the messages the turn completed with.
    let mut turns: Vec<(Value, Vec<Value>)> = Vec::new();
    let mut core = Core::start(&database, &before);
    for turn in 1..=9 {
        if turn == 8 {
            core.terminate();
            core = Core::start(&database, &after);
        }
        let frames = post(&core, "alpha", &format!("turn {turn}")).await;
        let end = if turn == 3 { "error" } else { "run.completed" };
        assert!(events(&frames).contains(&end), "turn {turn}");
        let completed = data(&frames, "assistant.completed")
            .iter()
            .map(|message| json!({"role": "assistant", "content": message["content"]}))
            .collect();
        turns.push((frames[1].data["user_message"].clone(), completed));
    }

    let (refines, requests): (Vec<Request>, Vec<Request>) = before
        .requests()
        .into_iter()
        .chain(after.requests())
        .partition(is_refine);
    let sent: Vec<&Vec<Value>> = requests
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap())
        .collect();
    assert_eq!(sent.len(), turns.len());
    assert_eq!(sent[0][1..], [turns[0].0.clone()]);
    let mut changed = Vec::new();
    for (index, pair) in sent.windows(2).enumerate() {
        let mut expected = pair[0].clone();
        expected.extend(turns[index].1.iter().cloned());
        expected.push(turns[index + 1].0.clone());
        if pair[1][0] == expected[0] {
            assert_eq!(*pair[1], expected, "request {}", index + 2);
        } else {
            changed.push(index + 2);
            // The cut is after turn 2: its two messages and turn 1's are gone, the rest is as it was.
            assert_eq!(pair[1][1..], expected[5..], "request {}", index + 2);
        }
    }
    assert_eq!(changed, [6]);

    let first = stored_prompt(sent[0][0]["content"].as_str().unwrap());
    assert!(first.ends_with(&format!("\n\n{PERSONA}")), "{first:?}");
    // Request 6 and, since nothing changes after it, every later one, the restarted core's too.
    let compressed = stored_prompt(sent[5][0]["content"].as_str().unwrap());
    let block = compressed
        .strip_prefix(first)
        .unwrap_or_else(|| panic!("{compressed:?} does not start with the stored prompt"));
    assert!(
        block.starts_with("\n\n## Earlier in this conversation"),
        "{block:?}"
    );
    assert!(block.contains("[sum:"), "{block:?}");
    assert!(block.contains(SUMMARY), "{block:?}");

    let [refine] = &refines[..] else {
        panic!("{} refine requests", refines.len());
    };
    for message in refine.body["messages"].as_array().unwrap() {
        let content = message["content"].as_str().unwrap();
        assert!(!content.contains(PERSONA), "{content:?}");
        assert!(!content.contains(first), "{content:?}");
    }
}

/// A conversation whose prompt was stored before the base texts sends it unchanged until its next compression, which
/// stores the prompt a new conversation gets (lina#1511).
#[tokio::test]
async fn an_old_prompt_is_kept_until_the_next_compression() {
    const OLD: &str = "You are Alpha, a LINA agent, from an older build.";
    let database = support::database("talk_compress_old_prompt");
    let owner = narrow(&database).await;
    // Turn 4's answer makes turn 5 compress before its request.
    let magpie = Magpie::start(vec![
        answer(1, SMALL),
        answer(2, SMALL),
        answer(3, SMALL),
        answer(4, LARGE),
        Reply::Stream(vec![SUMMARY.into()], None),
        answer(5, SMALL),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "turn 1").await;
    owner
        .execute(
            "UPDATE memory.conversations SET system_prompt = $1",
            &[&OLD],
        )
        .await
        .unwrap();
    for turn in 2..=5 {
        let frames = post(&core, "alpha", &format!("turn {turn}")).await;
        assert!(events(&frames).contains(&"run.completed"), "turn {turn}");
    }

    let systems: Vec<String> = magpie
        .requests()
        .iter()
        .filter(|request| !is_refine(request))
        .map(|request| {
            stored_prompt(request.body["messages"][0]["content"].as_str().unwrap()).to_owned()
        })
        .collect();
    assert_eq!(systems.len(), 5);
    assert_eq!(systems[1..4], [OLD; 3]);
    let (stored, ..) = row(&owner).await;
    let rest = stored
        .strip_prefix(&base())
        .unwrap_or_else(|| panic!("{:?} does not start with the base texts", opening(&stored)));
    assert!(
        rest.starts_with("\n\nYou are Alpha, a LINA agent."),
        "{rest:?}"
    );
    assert!(
        systems[4].starts_with(&format!("{stored}\n\n## Earlier in this conversation")),
        "{:?}",
        opening(&systems[4])
    );
}

/// A core killed while the summary call is out leaves the row as it was, and the next one compresses it whole.
#[tokio::test]
async fn a_core_killed_while_it_compresses_leaves_the_row_whole_or_unchanged() {
    let database = support::database("talk_compress_killed");
    let owner = narrow(&database).await;
    let magpie = Magpie::start(vec![
        answer(1, SMALL),
        answer(2, SMALL),
        answer(3, SMALL),
        answer(4, LARGE),
        Reply::Hold(vec![]),
    ]);
    let core = Core::start(&database, &magpie);
    for turn in 1..=4 {
        post(&core, "alpha", &format!("turn {turn}")).await;
    }
    let before = row(&owner).await;
    assert_eq!((&before.1, before.2, before.3), (&None, None, false));

    let _stream = send(&core, "alpha", "turn 5").await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !magpie.requests().iter().any(is_refine) {
        assert!(Instant::now() < deadline, "no refine request was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Drop kills the core with SIGKILL.
    drop(core);
    assert_eq!(row(&owner).await, before);

    let magpie = Magpie::start(vec![
        Reply::Stream(vec![SUMMARY.into()], None),
        answer(6, SMALL),
    ]);
    let core = Core::start(&database, &magpie);
    let frames = post(&core, "alpha", "turn 6").await;
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);

    let (system, summary, after_turn, stale) = row(&owner).await;
    assert_eq!(system, before.0);
    let summary = summary.expect("no summary block");
    assert!(summary.contains("[sum:"), "{summary:?}");
    assert!(summary.contains(SUMMARY), "{summary:?}");
    let second: i64 = owner
        .query_one(
            "SELECT seq FROM memory.turns ORDER BY seq OFFSET 1 LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!((after_turn, stale), (Some(second), false));
}
