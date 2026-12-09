//! `remember` (lina#1738): a line the agent keeps from the person's message of the turn is found by `search` in the next
//! conversation, of that agent and of another; a `replaces` takes the old line out of the cards and out of `search`, and
//! `open` still shows it with its successor; a line close to one kept comes back unwritten; a secret and a turn with no
//! message of the person's are refused.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support;

use super::{alpha, owner, post, results};

const PAGE: &str = "person:owner";

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

fn calls(calls: Vec<(&str, &str, Value)>) -> Reply {
    Reply::Calls(
        calls
            .into_iter()
            .map(|(id, name, arguments)| (id.to_owned(), name.to_owned(), arguments))
            .collect(),
    )
}

/// The parsed result of the call `id`, as the request carries it.
fn result(request: &Request, id: &str) -> Value {
    let (_, content) = results(&request.body)
        .into_iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result of {id} in {:?}", results(&request.body)));
    serde_json::from_str(&content).unwrap()
}

fn system(request: &Request) -> &str {
    request.body["messages"][0]["content"].as_str().unwrap()
}

/// The ref a result says it kept.
fn kept(result: &Value) -> String {
    result["kept"]
        .as_str()
        .unwrap_or_else(|| panic!("nothing kept in {result}"))
        .to_owned()
}

async fn page(owner: &Client, slug: &str, agent: &str) {
    owner
        .execute(
            "INSERT INTO brain.pages (slug, agent_id, type, title, compiled_truth, person)
             VALUES ($1, $2, 'person', 'owner', '', 'owner')",
            &[&slug, &agent],
        )
        .await
        .unwrap();
}

async fn line(owner: &Client, grade: &str, text: &str) -> i64 {
    owner
        .query_one(
            "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, '2026-11-20', $1, $2 FROM brain.pages WHERE slug = $3
             RETURNING line_id",
            &[&grade, &text, &PAGE],
        )
        .await
        .unwrap()
        .get(0)
}

async fn lines(owner: &Client) -> i64 {
    owner
        .query_one("SELECT count(*) FROM brain.lines", &[])
        .await
        .unwrap()
        .get(0)
}

fn two_agents(database: &support::Database) {
    alpha(database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
}

/// What the person said in one conversation and the agent kept is found by `search` in a later turn of that agent and
/// in the first turn of another agent, and the other agent's new conversation holds it in its person card.
#[tokio::test]
async fn a_line_kept_in_one_conversation_is_found_by_that_agent_and_by_another() {
    const FACT: &str = "Rowan keeps bees on the roof.";
    let database = support::database("talk_remember");
    two_agents(&database);
    let magpie = Magpie::start(vec![
        calls(vec![("call_keep", "remember", json!({"text": FACT}))]),
        said("Noted."),
        calls(vec![("call_search", "search", json!({"query": "bees"}))]),
        said("Bees."),
        calls(vec![("call_other", "search", json!({"query": "bees"}))]),
        said("Bees."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "I keep bees on the roof.").await;
    post(&core, "alpha", "What do I keep?").await;
    post(&core, "beta", "What does Rowan keep?").await;

    let sent = magpie.requests();
    let line = kept(&result(&sent[1], "call_keep"));
    for (request, call) in [(3, "call_search"), (5, "call_other")] {
        let found = result(&sent[request], call);
        let hit = found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| hit["kind"] == "line")
            .unwrap_or_else(|| panic!("no line hit in {found}"));
        assert_eq!((&hit["ref"], &hit["excerpt"]), (&json!(line), &json!(FACT)));
    }
    let card = system(&sent[4]);
    assert!(card.contains(&format!("- {FACT} (")), "{card}");
    assert!(card.contains(&format!(", {line})")), "{card}");
}

/// A line kept with `about: us` is the agent's own: it finds it, and another agent does not.
#[tokio::test]
async fn a_line_about_the_two_of_them_is_found_by_the_agent_that_kept_it_and_by_no_other() {
    const FACT: &str = "Rowan calls Alpha Al.";
    let database = support::database("talk_remember_us");
    two_agents(&database);
    let magpie = Magpie::start(vec![
        calls(vec![(
            "call_keep",
            "remember",
            json!({"text": FACT, "about": "us"}),
        )]),
        said("Noted."),
        calls(vec![("call_own", "search", json!({"query": "Alpha"}))]),
        said("Al."),
        calls(vec![("call_other", "search", json!({"query": "Alpha"}))]),
        said("Nothing."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Call you Al, you hear?").await;
    post(&core, "alpha", "What do I call you?").await;
    post(&core, "beta", "What is Rowan's name for Alpha?").await;

    let sent = magpie.requests();
    let own = result(&sent[3], "call_own");
    assert_eq!(
        own["hits"][0]["ref"],
        json!(kept(&result(&sent[1], "call_keep")))
    );
    assert_eq!(own["hits"][0]["whose"], json!("own"), "{own}");
    let other = result(&sent[5], "call_other");
    assert!(
        other["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["kind"] != "line"),
        "{other}"
    );
}

/// After a `replaces`, the next new conversation's person card holds the new line and not the old one, `search` finds
/// the new line only, and `open` shows the old line with its successor and an ended line with its end.
#[tokio::test]
async fn a_replaced_line_leaves_the_card_and_search_and_open_still_shows_it() {
    const OLD: &str = "Rowan lives in Lisbon.";
    const NEW: &str = "Rowan moved to Porto in December.";
    const ENDED: &str = "Rowan drinks oat milk.";
    let database = support::database("talk_remember_replaces");
    two_agents(&database);
    let owner = owner(&database).await;
    page(&owner, PAGE, "*").await;
    let old = line(&owner, "agent", OLD).await;
    let ended = line(&owner, "agent", ENDED).await;
    owner
        .execute(
            "UPDATE brain.lines SET state = 'ended', ended_at = now(), end_reason = 'gave_up' WHERE line_id = $1",
            &[&ended],
        )
        .await
        .unwrap();
    let magpie = Magpie::start(vec![
        calls(vec![(
            "call_replace",
            "remember",
            json!({"text": NEW, "replaces": format!("line:{old}")}),
        )]),
        said("Noted."),
        calls(vec![
            ("call_old", "open", json!({"ref": format!("line:{old}")})),
            (
                "call_ended",
                "open",
                json!({"ref": format!("line:{ended}")}),
            ),
            ("call_page", "open", json!({"ref": format!("page:{PAGE}")})),
            ("call_search", "search", json!({"query": "Lisbon"})),
        ]),
        said("Porto."),
        said("Hello."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "I moved from there to Porto in December.").await;
    post(&core, "alpha", "Where did I live?").await;
    post(&core, "beta", "hi").await;

    let sent = magpie.requests();
    let replaced = result(&sent[1], "call_replace");
    let new = kept(&replaced);
    assert_eq!(replaced["replaced"], json!(format!("line:{old}")));

    let opened = result(&sent[3], "call_old");
    assert_eq!(
        (
            opened["state"].as_str(),
            opened["text"].as_str(),
            opened["replaced_by"].as_str(),
            opened["now"].as_str()
        ),
        (Some("replaced"), Some(OLD), Some(new.as_str()), Some(NEW))
    );
    let ended = result(&sent[3], "call_ended");
    assert_eq!(ended["state"], json!("ended"));
    assert_eq!(ended["end_reason"], json!("gave_up"));
    assert!(
        ended["ended_at"].as_str().unwrap().ends_with('Z'),
        "{ended}"
    );
    let text = result(&sent[3], "call_page")["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        text.contains(&format!(
            "[line:{old}] 2026-11-20 agent replaced by {new}\n"
        )),
        "{text}"
    );
    assert!(text.contains(" gave_up"), "{text}");
    assert!(!text.contains(OLD) && !text.contains(ENDED), "{text}");
    let found = result(&sent[3], "call_search");
    assert!(
        found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["ref"] != json!(format!("line:{old}"))),
        "{found}"
    );

    let card = system(&sent[4]);
    assert!(card.contains(&format!("- {NEW} (")), "{card}");
    assert!(
        !card.contains("Lisbon") && !card.contains("oat milk"),
        "{card}"
    );
}

/// A line close to one kept writes nothing and comes back with the two ways to call again; `keeps` writes it beside;
/// the same text again is the line already kept.
#[tokio::test]
async fn a_similar_line_comes_back_unwritten_and_keeps_writes_it_beside() {
    const FACT: &str = "Rowan keeps bees on the roof.";
    const NEAR: &str = "Rowan keeps bees on the roof terrace.";
    let database = support::database("talk_remember_similar");
    alpha(&database);
    let owner = owner(&database).await;
    page(&owner, PAGE, "*").await;
    let first = format!("line:{}", line(&owner, "agent", FACT).await);
    let magpie = Magpie::start(vec![
        calls(vec![("call_near", "remember", json!({"text": NEAR}))]),
        said("Close."),
        calls(vec![(
            "call_keeps",
            "remember",
            json!({"text": NEAR, "keeps": first}),
        )]),
        said("Both."),
        calls(vec![("call_again", "remember", json!({"text": NEAR}))]),
        said("Known."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "The roof is a terrace.").await;
    post(&core, "alpha", "Both are true.").await;
    post(&core, "alpha", "Bees on the terrace, still.").await;

    let sent = magpie.requests();
    let near = result(&sent[1], "call_near");
    assert_eq!(near["similar"]["ref"], json!(first), "{near}");
    assert_eq!(near["similar"]["text"], json!(FACT), "{near}");
    let error = near["error"].as_str().unwrap();
    assert!(
        error.contains(&format!("replaces set to {first}"))
            && error.contains(&format!("keeps set to {first}")),
        "{error}"
    );
    assert!(near.get("kept").is_none(), "{near}");
    let beside = kept(&result(&sent[3], "call_keeps"));
    assert_ne!(beside, first);
    assert_eq!(
        result(&sent[5], "call_again"),
        json!({"kept": beside, "known": true})
    );
    assert_eq!(lines(&owner).await, 2);
}

/// A similar line from outside is named by its ref and date, never by its text.
#[tokio::test]
async fn a_similar_line_from_outside_comes_back_without_its_text() {
    const DEBT: &str = "Rowan owes Ivo Pell three hundred euros for the boat.";
    let database = support::database("talk_remember_external");
    alpha(&database);
    let owner = owner(&database).await;
    page(&owner, PAGE, "*").await;
    let external = line(&owner, "external", DEBT).await;
    let magpie = Magpie::start(vec![
        calls(vec![(
            "call_near",
            "remember",
            json!({"text": "Rowan owes Ivo Pell three hundred euros for the boat repair."}),
        )]),
        said("Close."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "I owe for the boat repair.").await;

    let sent = magpie.requests();
    let near = result(&sent[1], "call_near");
    assert_eq!(
        near["similar"]["ref"],
        json!(format!("line:{external}")),
        "{near}"
    );
    assert_eq!(near["similar"]["grade"], json!("external"), "{near}");
    assert!(!near.to_string().contains("Ivo Pell"), "{near}");
    assert_eq!(lines(&owner).await, 1);
}

/// Nothing is written for an empty or long text, a secret, an agent's page, or a ref that is not a line.
#[tokio::test]
async fn a_call_the_tool_refuses_writes_nothing_and_a_secret_points_to_the_secrets_tool() {
    let database = support::database("talk_remember_refused");
    alpha(&database);
    let token = format!("ghp_{}", "a1B2c3".repeat(6));
    let magpie = Magpie::start(vec![
        calls(vec![
            (
                "call_secret",
                "remember",
                json!({"text": format!("Rowan's token is {token}.")}),
            ),
            ("call_empty", "remember", json!({"text": "  "})),
            ("call_long", "remember", json!({"text": "x".repeat(301)})),
            (
                "call_agent",
                "remember",
                json!({"text": "Beta is away.", "about": "beta"}),
            ),
            (
                "call_ref",
                "remember",
                json!({"text": "Rowan keeps bees.", "replaces": "12"}),
            ),
        ]),
        said("No."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "My token is on the next line.").await;

    let sent = magpie.requests();
    let refused = result(&sent[1], "call_secret");
    assert!(refused["error"].as_str().unwrap().contains("secrets tool"));
    assert!(!refused.to_string().contains(&token));
    for call in ["call_empty", "call_long", "call_ref"] {
        assert!(result(&sent[1], call)["error"].is_string(), "{call}");
    }
    // `about` is not one the tool's schema allows, so the engine refuses the call before the core's tool reads it.
    let (_, invalid) = results(&sent[1].body)
        .into_iter()
        .find(|(call, _)| call == "call_agent")
        .unwrap();
    assert!(
        invalid.starts_with("Validation failed for tool \"remember\":")
            && invalid.contains("about"),
        "{invalid}"
    );
    assert_eq!(lines(&owner(&database).await).await, 0);
}

/// A turn whose person's message is gone has no source: the tool refuses and writes nothing.
#[tokio::test]
async fn a_turn_with_no_message_of_the_person_keeps_nothing() {
    let database = support::database("talk_remember_no_message");
    alpha(&database);
    let (open, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::GatedCalls(
            vec![(
                "call_keep".into(),
                "remember".into(),
                json!({"text": "Rowan keeps bees."}),
            )],
            gate,
        ),
        said("No."),
    ]);
    let core = Core::start(&database, &magpie);
    let owner = owner(&database).await;

    tokio::join!(post(&core, "alpha", "I keep bees."), async {
        let deadline = Instant::now() + Duration::from_secs(30);
        while magpie.requests().is_empty() {
            assert!(Instant::now() < deadline, "magpie got no request");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        owner
            .execute(
                "UPDATE memory.messages SET forgotten_at = now() WHERE role = 'user'",
                &[],
            )
            .await
            .unwrap();
        open.send(()).unwrap();
    });

    let refused = result(&magpie.requests()[1], "call_keep");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("no message of the person's"),
        "{refused}"
    );
    assert_eq!(lines(&owner).await, 0);
}
