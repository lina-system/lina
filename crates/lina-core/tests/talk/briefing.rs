//! The briefing in a stored system prompt (lina#1410): the person's fixed rules, the person card and the relationship
//! card, between the base texts and who the agent is. It is rendered when a conversation or a goal session is created
//! and at a compression.

use serde_json::json;
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support;

use super::{alpha, base, events, owner, post, stored_prompt};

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

/// The section of `prompt` under `heading`, up to the next part of the briefing or who the agent is.
fn section<'a>(prompt: &'a str, heading: &str) -> &'a str {
    let from = &prompt[prompt
        .find(&format!("\n\n{heading}\n"))
        .unwrap_or_else(|| panic!("no {heading:?} in the prompt"))
        + 2..];
    let to = ["\n\n## Your card about the person\n", "\n\nYou are "]
        .iter()
        .filter_map(|next| from.find(next))
        .min()
        .unwrap();
    &from[..to]
}

/// A new conversation's first request carries the head, the base texts, the fixed rules, the person card, the
/// relationship card, then who the agent is and its persona; and with two marked files the card names both and gives
/// neither's text.
#[tokio::test]
async fn a_new_conversation_carries_the_rules_and_the_cards_before_who_the_agent_is() {
    let database = support::database("talk_briefing");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let owner = owner(&database).await;

    rule(&owner, "agent:alpha", "2026-11-01", "Put the day first.").await;
    rule(&owner, "*", "2026-11-02", "Answer in\n\nshort   sentences.").await;
    rule(&owner, "agent:gamma", "2026-11-03", "Speak only of tides.").await;

    page(
        &owner,
        FILE,
        "*",
        Some("people/rowan-vale.md"),
        "Rowan Vale keeps bees on the roof.",
    )
    .await;
    page(&owner, "person:owner", "*", None, "").await;
    let in_file = line(
        &owner,
        FILE,
        "2026-11-10",
        "owner",
        "Rowan takes calls early.",
    )
    .await;
    line(
        &owner,
        "person:owner",
        "2026-11-18",
        "agent",
        "ROWAN VALE KEEPS BEES",
    )
    .await;
    let reviews = line(
        &owner,
        "person:owner",
        "2026-11-21",
        "agent",
        "Rowan reviews on Mondays.",
    )
    .await;
    line(
        &owner,
        "person:owner",
        "2026-11-22",
        "external",
        "Rowan owes a stranger money.",
    )
    .await;
    let dentist = line(
        &owner,
        "person:owner",
        "2026-11-23",
        "external",
        "Rowan sees a dentist.",
    )
    .await;
    owner
        .execute(
            "WITH yes AS (
                INSERT INTO memory.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
                VALUES ('alpha:yes', 'agent', 'alpha', 'user', 'owner', 'agent', 'yes', 'x', now())
                RETURNING message_id)
             UPDATE brain.lines SET confirmed_by = (SELECT message_id FROM yes) WHERE line_id = $1",
            &[&dentist],
        )
        .await
        .unwrap();

    page(
        &owner,
        "person:owner@alpha",
        "alpha",
        None,
        "Rowan likes the calendar first.",
    )
    .await;
    let nickname = line(
        &owner,
        "person:owner@alpha",
        "2026-11-24",
        "agent",
        "Rowan calls Alpha Al.",
    )
    .await;

    let magpie = Magpie::start(vec![said("Hello."), said("Hello.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "hi").await;

    let rules = "## The person's fixed rules\n- Answer in short sentences. (2026-11-02)\n\
                 - Put the day first. (2026-11-01)";
    let person = format!(
        "## The person card\nThe person's own file, page:{FILE}, as written on 2026-11-20. A dated line below that is \
         newer than the file wins over it.\n\nRowan Vale keeps bees on the roof.\n\n\
         [line:{in_file}] 2026-11-10 owner Rowan takes calls early.\n\
         [line:{reviews}] 2026-11-21 agent Rowan reviews on Mondays.\n\
         [line:{dentist}] 2026-11-23 external Rowan sees a dentist."
    );
    let relationship = format!(
        "## Your card about the person\nRowan likes the calendar first.\n\n\
         [line:{nickname}] 2026-11-24 agent Rowan calls Alpha Al."
    );
    let first = &magpie.requests()[0];
    assert_eq!(
        stored_prompt(system(first)),
        [
            &base(),
            rules,
            &person,
            &relationship,
            "You are Alpha, a LINA agent.\nYour domain: Keeps the calendar.",
            "Alpha answers warmly.",
        ]
        .join("\n\n")
    );
    assert!(!system(first).contains(['{', '}']));
    assert!(!first.body.to_string().contains("owes a stranger"));

    page(
        &owner,
        "people/rowan-old",
        "*",
        Some("people/rowan-old.md"),
        "Rowan once rowed for a club.",
    )
    .await;
    post(&core, "beta", "hi").await;
    let second = system(&magpie.requests()[1]).to_owned();
    let card = section(&second, "## The person card");
    assert!(
        card.starts_with(&format!(
            "## The person card\nMore than one file is marked as the person's own, so none is shown here: \
             page:people/rowan-old, page:{FILE}.\n\n"
        )),
        "{card:?}"
    );
    assert!(card.contains("Rowan takes calls early."), "{card:?}");
    assert!(!second.contains("keeps bees on the roof"), "{card:?}");
    assert!(!second.contains("rowed for a club"), "{card:?}");
    assert!(!second.contains("## Your card about the person"));
}

/// Over twenty turns, a failed turn, a restart and a compression, with a line added to the person's page on the way,
/// the stored part of the system message changes only at the compression, and the whole message also when the day does.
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
