//! The briefing in a stored system prompt (lina#1410): the person's fixed rules, the person section and the relationship
//! card, between the base texts and who the agent is. It is rendered when a conversation or a goal session is created
//! and at a compression; a conversation renders again after a pause longer than the cache life (lina#1855), and a goal
//! session once the fixed rules changed. On the engine the system message is the stored prompt alone: the calendar opens
//! the turn's first message, and a summary block is the first message of a shortened session (docs/core/engine.md).

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, TOKEN};
use crate::support;

use super::{alpha, base, client, data, events, owner, post, text_of};

/// The sentences the summary refiner's and the person refiner's system prompts keep verbatim.
const SUMMARISES: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const EXTRACTS: &str = "never draw a fact from what the agent said";
const SUMMARY: &str = "They planned the week.";
const COMPRESSED: &str = "## Earlier in this conversation";

const FILE: &str = "people/rowan-vale";
const OPENING: &str = "What you know of the person, as it stood when this prompt was last written.";
const WHO: &str = "You are Alpha, a LINA agent.\nYour domain: Keeps the calendar.";
const PERSONA: &str = "Alpha answers warmly.";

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
    let to = [
        "\n\n## The person\n",
        "\n\n## You and the person\n",
        "\n\nYou are ",
    ]
    .iter()
    .filter_map(|next| from.find(next))
    .min()
    .unwrap();
    &from[..to]
}

/// A new conversation's first request carries the head, the base texts, the fixed rules, the person section, the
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
        "## The person\nAs of 2026-11-20, page:{FILE}. A newer line below wins over it.\n\n\
         Rowan Vale keeps bees on the roof.\n\n\
         - Rowan takes calls early. (2026-11-10, line:{in_file})\n\
         - Rowan reviews on Mondays. (2026-11-21, line:{reviews})\n\
         - Rowan sees a dentist. (2026-11-23, from someone else, line:{dentist})"
    );
    let relationship = format!(
        "## You and the person\nRowan likes the calendar first.\n\n\
         - Rowan calls Alpha Al. (2026-11-24, line:{nickname})"
    );
    let first = &magpie.requests()[0];
    assert_eq!(
        system(first),
        [
            &base(),
            OPENING,
            rules,
            &person,
            &relationship,
            WHO,
            PERSONA,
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
    let card = section(&second, "## The person");
    assert!(
        card.starts_with(&format!(
            "## The person\nMore than one file is marked as the person's own, so none is shown here: \
             page:people/rowan-old, page:{FILE}.\n\n"
        )),
        "{card:?}"
    );
    assert!(card.contains("Rowan takes calls early."), "{card:?}");
    assert!(!second.contains("keeps bees on the roof"), "{card:?}");
    assert!(!second.contains("rowed for a club"), "{card:?}");
    assert!(!second.contains("## You and the person"));
}

/// With nothing to brief, the stored prompt is the base texts, who the agent is and its persona, as before the briefing;
/// with one line on the person's page, the briefing's opening line is there once, before the person section.
#[tokio::test]
async fn nothing_to_brief_leaves_the_prompt_as_it_was_and_one_line_opens_the_briefing() {
    let database = support::database("talk_briefing_empty");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let owner = owner(&database).await;
    let magpie = Magpie::start(vec![said("Hello."), said("Hello.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "hi").await;
    assert_eq!(
        system(&magpie.requests()[0]),
        [&base(), WHO, PERSONA].join("\n\n")
    );

    page(&owner, "person:owner", "*", None, "").await;
    let id = line(
        &owner,
        "person:owner",
        "2026-11-21",
        "agent",
        "Rowan reviews on Mondays.",
    )
    .await;
    post(&core, "beta", "hi").await;
    let second = system(&magpie.requests()[1]).to_owned();
    assert_eq!(second.matches(OPENING).count(), 1, "{second:?}");
    assert!(
        second.contains(&format!(
            "\n\n{OPENING}\n\n## The person\n\n- Rowan reviews on Mondays. (2026-11-21, line:{id})\n\nYou are "
        )),
        "{second:?}"
    );
}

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

    let requests: Vec<Request> = magpie
        .requests()
        .into_iter()
        .filter(|request| {
            !system(request).contains(SUMMARISES) && !system(request).contains(EXTRACTS)
        })
        .collect();
    assert_eq!(requests.len(), 20);
    let changed = |parts: &[&str]| -> Vec<usize> {
        (1..parts.len())
            .filter(|&index| parts[index] != parts[index - 1])
            .map(|index| index + 1)
            .collect()
    };
    let stored: Vec<&str> = requests.iter().map(system).collect();
    assert_eq!(changed(&stored), [16]);
    assert!(stored[0].contains("Rowan keeps bees."));
    assert!(!stored[14].contains(ADDED));
    assert!(stored[15].contains(ADDED));
    for (index, request) in requests.iter().enumerate().skip(15) {
        let block = text_of(&request.body["messages"][1]);
        assert!(block.contains(COMPRESSED), "request {}: {block}", index + 1);
        assert!(block.contains(SUMMARY), "request {}: {block}", index + 1);
    }
    // The calendar opens the message the person sent, the last one of a turn's request, so the day changes there.
    let calendars: Vec<String> = requests
        .iter()
        .map(|request| {
            let said = text_of(request.body["messages"].as_array().unwrap().last().unwrap());
            said.split_once("\n\n").unwrap().0.to_owned()
        })
        .collect();
    let calendars: Vec<&str> = calendars.iter().map(String::as_str).collect();
    assert_eq!(changed(&calendars), [12]);
    let day = |calendar: &str| calendar.split_whitespace().nth(3).unwrap().to_owned();
    assert!(day(calendars[11]) > day(calendars[10]));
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
    system(requests.last().unwrap()).to_owned()
}

/// A pause of half an hour is inside the cache life: the gateway keeps a cached start for an hour, so a briefing changed
/// meanwhile stays out of the next request and its system message is the one the last request cached.
#[tokio::test]
async fn half_an_hour_after_a_turn_the_next_request_keeps_the_cached_system_message() {
    let database = support::database("talk_briefing_half_hour");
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
    let magpie = Magpie::start(vec![said("Noted."), said("Noted.")]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "hi").await;
    let first = newest(&magpie);
    file_says(&owner, "Rowan Vale keeps hens now.").await;
    owner
        .execute(
            "UPDATE memory.turns SET ended_at = ended_at - interval '30 minutes' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    post(&core, "alpha", "back again").await;
    assert_eq!(newest(&magpie), first);
}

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
    // A block reaches the engine only in the lines a compaction writes, so the row is where it stays as it was.
    let block: Option<String> = owner
        .query_one(
            "SELECT summary FROM memory.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(block.as_deref(), Some(BLOCK));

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

/// After a pause, a briefing that reads as the stored prompt does stores nothing.
#[tokio::test]
async fn after_a_pause_an_unchanged_briefing_stores_nothing() {
    let database = support::database("talk_briefing_pause_same");
    alpha(&database);
    let owner = owner(&database).await;
    rule(&owner, "*", "2026-11-02", "Answer in short sentences.").await;
    let magpie = Magpie::start(vec![said("Noted."), said("Noted.")]);
    let core = Core::start(&database, &magpie);
    let version = async || -> String {
        owner
            .query_one(
                "SELECT xmin::text FROM memory.conversations WHERE agent_id = 'alpha'",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };

    post(&core, "alpha", "hi").await;
    let before = version().await;
    pause(&owner).await;
    post(&core, "alpha", "back again").await;
    assert_eq!(version().await, before);
    let requests = magpie.requests();
    assert_eq!(system(&requests[1]), system(&requests[0]));
}

/// The goal session's requests offer `plan`; every other request is a conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn opens_a_goal(call: &str) -> Reply {
    let arguments: Value = json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "A date for the honey."});
    Reply::Calls(vec![(call.to_owned(), "goal_open".to_owned(), arguments)])
}

/// Writes to the goal of `agent` in its conversation and returns the system message of the request that turn made.
async fn told(core: &Core, owner: &Client, magpie: &Magpie, agent: &str) -> String {
    let goal: String = owner
        .query_one(
            "SELECT goal_id::text FROM work.goals WHERE agent = $1",
            &[&agent],
        )
        .await
        .unwrap()
        .get(0);
    let before = magpie.requests().len();
    let api = core.agents.strip_suffix("/agents").unwrap();
    let body = client()
        .post(format!("{api}/work/items/{goal}/talk"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Where does it stand?"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
    let requests = magpie.requests();
    let request = &requests[before];
    assert_eq!(session(request), "goal");
    system(request).to_owned()
}

/// A goal session carries the briefing of the moment it was opened, agent b none of agent a's relationship card; a new
/// line alone renders nothing again, and a new fixed rule reaches the goal's next request.
#[tokio::test]
async fn a_goal_session_carries_the_briefing_and_renders_again_when_the_rules_change() {
    let database = support::database("talk_briefing_goal");
    for agent in ["a", "b"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let owner = owner(&database).await;
    page(
        &owner,
        FILE,
        "*",
        Some("people/rowan-vale.md"),
        "Rowan Vale keeps bees on the roof.",
    )
    .await;
    page(&owner, "person:owner", "*", None, "").await;
    page(
        &owner,
        "person:owner@a",
        "a",
        None,
        "Rowan asks a about bees.",
    )
    .await;

    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", opens_a_goal("first")),
            ("app", said("Opened.")),
            ("app", opens_a_goal("second")),
            ("app", said("Opened.")),
            ("goal", said("Planning.")),
            ("goal", said("Planning.")),
            ("goal", said("Planning.")),
        ],
    );
    // The goal driver is off, so a goal's session runs only when the person writes to the goal.
    let core = Core::start(&database, &magpie);
    for agent in ["a", "b"] {
        let frames = post(&core, agent, "Plan the harvest.").await;
        assert_eq!(data(&frames, "run.completed").len(), 1);
    }
    let chat = system(&magpie.requests()[0]).to_owned();
    line(
        &owner,
        "person:owner",
        "2026-11-26",
        "agent",
        "Rowan sold ten jars.",
    )
    .await;

    let of_a = told(&core, &owner, &magpie, "a").await;
    assert_eq!(
        of_a,
        format!("{chat}\n\n{}", include_str!("../../src/goal.md").trim())
    );
    assert!(of_a.contains("Rowan asks a about bees."));
    let of_b = told(&core, &owner, &magpie, "b").await;
    assert!(!of_b.contains("## You and the person"));
    assert!(!of_b.contains("Rowan asks a about bees."));
    assert_eq!(
        section(&of_a, "## The person"),
        section(&of_b, "## The person")
    );

    rule(&owner, "*", "2026-11-27", "Name the weather first.").await;
    let again = told(&core, &owner, &magpie, "a").await;
    assert_eq!(
        section(&again, "## The person's fixed rules"),
        "## The person's fixed rules\n- Name the weather first. (2026-11-27)"
    );
    // The whole prompt is rendered again, so the line comes with it, and the store keeps it.
    assert!(section(&again, "## The person").contains("Rowan sold ten jars."));
    let kept: String = owner
        .query_one(
            "SELECT system_prompt FROM memory.conversations WHERE agent_id = 'a' AND kind = 'goal'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, again);
}
