//! A line `search` finds names the page it is on, the shared one or the agent's own, and `open` on one page of a
//! person names the other when the caller has it (lina#1750).

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, owner, post, results};

const SHARED_LINE: &str = "Rowan keeps bees on the roof.";
const OWN_LINE: &str = "Rowan uses the nickname Pip.";
const SHARED_PAGE: &str = "page:person:owner";
const OWN_PAGE: &str = "page:person:owner@alpha";
const SEARCH_SENTENCE: &str =
    "A line is on the page every agent shares or on your own page, and the hit names which.";
const OPEN_SENTENCE: &str = "A person's shared page and your own page about the same person are two pages, and opening \
     one names the other when it exists.";

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
}

fn parsed(body: &Value) -> Vec<(String, Value)> {
    results(body)
        .into_iter()
        .map(|(call, content)| (call, serde_json::from_str(&content).unwrap()))
        .collect()
}

fn description(body: &Value, name: &str) -> String {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == name)
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn person_page(owner: &Client, slug: &str, agent: &str) {
    owner
        .execute(
            "INSERT INTO brain.pages (slug, agent_id, type, title, compiled_truth, person)
             VALUES ($1, $2, 'person', 'owner', '', 'owner')",
            &[&slug, &agent],
        )
        .await
        .unwrap();
}

async fn line(owner: &Client, slug: &str, at: &str, text: &str) -> i64 {
    owner
        .query_one(
            "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, $2::text::date, 'agent', $3 FROM brain.pages WHERE slug = $1
             RETURNING line_id",
            &[&slug, &at, &text],
        )
        .await
        .unwrap()
        .get(0)
}

fn hit<'a>(results: &'a [(String, Value)], id: &str) -> &'a Value {
    &results
        .iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("{id} missing in {results:?}"))
        .1
}

#[tokio::test]
async fn a_line_hit_names_its_page_and_opening_one_page_names_the_other() {
    let database = support::database("talk_page_scope");
    alpha(&database);
    let owner = owner(&database).await;
    person_page(&owner, "person:owner", "*").await;
    person_page(&owner, "person:owner@alpha", "alpha").await;
    let shared = line(&owner, "person:owner", "2026-11-21", SHARED_LINE).await;
    let own = line(&owner, "person:owner@alpha", "2026-11-24", OWN_LINE).await;

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_shared", "search", json!({"query": "bees"})),
            call("call_own", "search", json!({"query": "nickname"})),
            call("call_shared_page", "open", json!({"ref": SHARED_PAGE})),
            call("call_own_page", "open", json!({"ref": OWN_PAGE})),
        ]),
        said("Both pages."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "What is filed about me?").await;

    let sent = magpie.requests();
    assert_eq!(
        description(&sent[0].body, "search")
            .matches(SEARCH_SENTENCE)
            .count(),
        1
    );
    assert_eq!(
        description(&sent[0].body, "open")
            .matches(OPEN_SENTENCE)
            .count(),
        1
    );
    let results = parsed(&sent[1].body);
    let shared_hit = &hit(&results, "call_shared")["hits"][0];
    let own_hit = &hit(&results, "call_own")["hits"][0];
    let shared_ref = format!("line:{shared}");
    let own_ref = format!("line:{own}");
    assert_eq!(
        (
            shared_hit["ref"].as_str(),
            shared_hit["kind"].as_str(),
            shared_hit["excerpt"].as_str(),
            shared_hit["page"].as_str(),
            shared_hit["whose"].as_str(),
        ),
        (
            Some(shared_ref.as_str()),
            Some("line"),
            Some(SHARED_LINE),
            Some(SHARED_PAGE),
            Some("shared"),
        )
    );
    assert_eq!(
        (
            own_hit["ref"].as_str(),
            own_hit["page"].as_str(),
            own_hit["whose"].as_str(),
        ),
        (Some(own_ref.as_str()), Some(OWN_PAGE), Some("own"))
    );
    let shared_page = hit(&results, "call_shared_page");
    let own_page = hit(&results, "call_own_page");
    assert_eq!(shared_page["own"], json!(OWN_PAGE));
    assert!(shared_page.get("shared").is_none(), "{shared_page}");
    assert_eq!(own_page["shared"], json!(SHARED_PAGE));
    assert!(own_page.get("own").is_none(), "{own_page}");
    assert!(
        shared_page["text"].as_str().unwrap().contains(SHARED_LINE),
        "{shared_page}"
    );
}

#[tokio::test]
async fn a_shared_page_with_no_page_of_the_caller_names_none() {
    let database = support::database("talk_page_scope_alone");
    alpha(&database);
    let owner = owner(&database).await;
    person_page(&owner, "person:owner", "*").await;
    let shared = line(&owner, "person:owner", "2026-11-21", SHARED_LINE).await;

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_search", "search", json!({"query": "bees"})),
            call("call_open", "open", json!({"ref": SHARED_PAGE})),
        ]),
        said("Only the shared page."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "What is filed about me?").await;

    let results = parsed(&magpie.requests()[1].body);
    let found = &hit(&results, "call_search")["hits"][0];
    assert_eq!(found["ref"], json!(format!("line:{shared}")));
    assert_eq!(found["page"], json!(SHARED_PAGE));
    assert_eq!(found["whose"], json!("shared"));
    let opened = hit(&results, "call_open");
    assert!(opened.get("own").is_none(), "{opened}");
    assert!(opened.get("shared").is_none(), "{opened}");
}
