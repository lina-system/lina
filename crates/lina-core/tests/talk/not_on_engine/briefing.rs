//! The briefing of the old loop (lina#1410): what a turn on the engine does differently by design.

use serde_json::json;
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support;

use crate::{alpha, events, owner, post, stored_prompt};

/// The sentences the summary refiner's and the person refiner's system prompts keep verbatim.
const SUMMARISES: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const EXTRACTS: &str = "never draw a fact from what the agent said";
const SUMMARY: &str = "They planned the week.";
const COMPRESSED: &str = "\n\n## Earlier in this conversation";

const FILE: &str = "people/rowan-vale";

/// A page of the person or about them: `path` makes it a file, `marked` the file the person marked as theirs, and an
/// `agent` other than '*' that agent's private page.
async fn page(owner: &Client, slug: &str, agent: &str, path: Option<&str>, text: &str) {
    let marked = path.map(|_| "owner");
    let person = path.is_none().then_some("owner");
    owner
        .execute(
            "INSERT INTO brain.pages (slug, agent_id, path, type, title, compiled_truth, content_sha256, person,
                                      marked_person, compiled_at)
             VALUES ($1, $2, $3, 'person', $1, $4, $5, $6, $7, '2026-11-20 12:00+00')",
            &[&slug, &agent, &path, &text, &path, &person, &marked],
        )
        .await
        .unwrap();
}

/// A line of the page, and its id.
async fn line(owner: &Client, slug: &str, at: &str, grade: &str, text: &str) -> i64 {
    owner
        .query_one(
            "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, $2::text::date, $3, $4 FROM brain.pages WHERE slug = $1
             RETURNING line_id",
            &[&slug, &at, &grade, &text],
        )
        .await
        .unwrap()
        .get(0)
}

/// An active rule of conduct said at noon UTC of `day`, for all agents when `agent` is '*'.
async fn rule(owner: &Client, agent: &str, day: &str, statement: &str) {
    owner
        .execute(
            "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid,
                                                said_at, recorded_by, status)
             VALUES (gen_random_uuid(), 1, 'conduct', CASE WHEN $1 = '*' THEN 'all' ELSE 'agent' END, $1, $3, 'told',
                     ($2::text || ' 12:00+00')::timestamptz, 'agent:alpha', 'active')",
            &[&agent, &day, &statement],
        )
        .await
        .unwrap();
}

fn said(words: &str) -> Reply {
    Reply::Stream(vec![words.into()], None)
}

fn system(request: &Request) -> &str {
    request.body["messages"][0]["content"].as_str().unwrap()
}

/// lina#106: on the engine the system message is the stored prompt alone, so it changes only at a compaction, the day
/// changes in the calendar that opens the person's message, and the summary is the session's first message; the
/// engine's case is engine_talk's briefing::the_briefing_changes_only_at_a_compression.
/// Over twenty turns inside the cache life, a failed turn, a restart and a compression, with a line added to the
/// person's page on the way, the stored part of the system message changes only at the compression, and the whole
/// message also when the day does.
#[tokio::test]
async fn the_briefing_changes_only_at_a_compression() {
    const ADDED: &str = "Rowan keeps Fridays free.";
    let database = support::database("talk_briefing_frozen");
    alpha(&database);
    let owner = owner(&database).await;
    // UTC-12 here and UTC+14 below are more than a day apart, so the later one is always a later day.
    owner
        .execute(
            "UPDATE memory.agents SET context_window = 4000, timezone = 'Etc/GMT+12' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    rule(&owner, "*", "2026-11-02", "Answer in short sentences.").await;
    page(&owner, "person:owner", "*", None, "").await;
    line(
        &owner,
        "person:owner",
        "2026-11-18",
        "agent",
        "Rowan keeps bees.",
    )
    .await;

    // The refiners run as they do in a core. Turn 3 is refused, and turn 15's answer makes turn 16 compress.
    let mut turn = 0;
    let magpie = Magpie::answering(move |request| {
        let asked = system(request);
        if asked.contains(SUMMARISES) {
            return said(SUMMARY);
        }
        if asked.contains(EXTRACTS) {
            return said(r#"{"conclusions": []}"#);
        }
        turn += 1;
        if turn == 3 {
            return Reply::Status(
                400,
                json!({"error": {"message": "upstream down"}}).to_string(),
            );
        }
        let tokens = if turn == 15 { 3_500 } else { 100 };
        Reply::Stream(
            vec![format!("Answer {turn}: {}", "ok".repeat(520))],
            Some(json!({"prompt_tokens": tokens})),
        )
    });

    let mut core = Core::start(&database, &magpie);
    for turn in 1..=20 {
        match turn {
            6 => {
                line(&owner, "person:owner", "2026-11-25", "agent", ADDED).await;
            }
            9 => {
                core.terminate();
                core = Core::start(&database, &magpie);
            }
            12 => {
                owner
                    .execute(
                        "UPDATE memory.agents SET timezone = 'Pacific/Kiritimati' WHERE agent_id = 'alpha'",
                        &[],
                    )
                    .await
                    .unwrap();
            }
            _ => {}
        }
        let message = format!("turn {turn}: {}", "and more of the week. ".repeat(5));
        let frames = post(&core, "alpha", &message).await;
        let end = if turn == 3 { "error" } else { "run.completed" };
        assert!(events(&frames).contains(&end), "turn {turn}");
    }

    let systems: Vec<String> = magpie
        .requests()
        .iter()
        .filter(|request| {
            !system(request).contains(SUMMARISES) && !system(request).contains(EXTRACTS)
        })
        .map(|request| system(request).to_owned())
        .collect();
    assert_eq!(systems.len(), 20);
    let changed = |parts: &[&str]| -> Vec<usize> {
        (1..parts.len())
            .filter(|&index| parts[index] != parts[index - 1])
            .map(|index| index + 1)
            .collect()
    };
    let stored: Vec<&str> = systems
        .iter()
        .map(|system| stored_prompt(system).split(COMPRESSED).next().unwrap())
        .collect();
    assert_eq!(changed(&stored), [16]);
    assert!(stored[0].contains("Rowan keeps bees."));
    assert!(!stored[14].contains(ADDED));
    assert!(stored[15].contains(ADDED));
    assert!(systems[15].contains(SUMMARY));
    let whole: Vec<&str> = systems.iter().map(String::as_str).collect();
    assert_eq!(changed(&whole), [12, 16]);
    let day = |system: &str| system.split_whitespace().nth(3).unwrap().to_owned();
    assert!(day(&systems[11]) > day(&systems[10]));
    assert!(
        magpie
            .requests()
            .iter()
            .any(|request| system(request).contains(EXTRACTS)),
        "the person refiner did not run"
    );
}

/// Moves every ended turn of the agent's conversations a day back, longer than any cache life.
async fn pause(owner: &Client) {
    owner
        .execute(
            "UPDATE memory.turns SET ended_at = ended_at - interval '1 day' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
}

async fn file_says(owner: &Client, text: &str) {
    owner
        .execute(
            "UPDATE brain.pages SET compiled_truth = $2 WHERE slug = $1",
            &[&FILE, &text],
        )
        .await
        .unwrap();
}

/// The stored part of the system message of the newest request.
fn newest(magpie: &Magpie) -> String {
    let requests = magpie.requests();
    stored_prompt(system(requests.last().unwrap())).to_owned()
}

/// lina#106: on the engine a summary block reaches the model only in the lines a compaction writes, never at the end of
/// the system message; the engine's case is engine_talk's
/// briefing::after_a_pause_longer_than_the_cache_life_a_turn_carries_the_briefing_as_it_reads_now.
/// A marked file changed inside the cache life is not in the next turn's request; after a pause it is, with no
/// compression and the summary block as it was. A file changed during a pause is in the next turn's request.
#[tokio::test]
async fn after_a_pause_longer_than_the_cache_life_a_turn_carries_the_briefing_as_it_reads_now() {
    const HENS: &str = "Rowan Vale keeps hens now.";
    const GOATS: &str = "Rowan Vale keeps goats.";
    const BLOCK: &str = "## Earlier in this conversation\n\nThey met.";
    let database = support::database("talk_briefing_pause");
    alpha(&database);
    let owner = owner(&database).await;
    page(
        &owner,
        FILE,
        "*",
        Some("people/rowan-vale.md"),
        "Rowan Vale keeps bees on the roof.",
    )
    .await;
    let magpie = Magpie::start((0..4).map(|_| said("Noted.")).collect());
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "hi").await;
    assert!(newest(&magpie).contains("keeps bees"));
    owner
        .execute(
            "UPDATE memory.conversations SET summary = $1 WHERE agent_id = 'alpha'",
            &[&BLOCK],
        )
        .await
        .unwrap();

    file_says(&owner, HENS).await;
    post(&core, "alpha", "still there?").await;
    assert!(!newest(&magpie).contains(HENS), "{}", newest(&magpie));

    pause(&owner).await;
    post(&core, "alpha", "back again").await;
    let after = newest(&magpie);
    assert!(after.contains(HENS), "{after}");
    assert!(after.ends_with(&format!("\n\n{BLOCK}")), "{after}");

    pause(&owner).await;
    file_says(&owner, GOATS).await;
    post(&core, "alpha", "and now?").await;
    assert!(newest(&magpie).contains(GOATS));
    assert!(
        magpie
            .requests()
            .iter()
            .all(|request| !system(request).contains(SUMMARISES)),
        "a compression ran"
    );
}
