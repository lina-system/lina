//! The reads of the reports and the work settings, which rows of the store hold: what each shows, what each refuses.

use lina_core::store::{AgentId, Store};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tokio_postgres::NoTls;
use uuid::Uuid;

use super::{Magpie, TOKEN, agents, client, get, send, store as connect, support, url};
use crate::server::Core;
use crate::support::Database;

/// One version of a report: its title, summary and body.
type Version = (&'static str, &'static str, &'static str);

/// A report written by `agent` as `agent` does, with these versions oldest first, the newest being the report's body.
pub(super) async fn report(
    store: &Store,
    agent: &str,
    id: &str,
    item: Option<Uuid>,
    private: bool,
    versions: &[Version],
) {
    let owner = AgentId::new(agent);
    let item = item.map(|item| item.to_string());
    let (title, summary, _) = versions.last().unwrap();
    let newest = i32::try_from(versions.len()).unwrap();
    store
        .scoped(&owner, async |transaction| {
            transaction
                .execute(
                    "INSERT INTO reports.report (report_id, agent_id, title, summary, goal, private, version)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    &[&id, &agent, title, summary, &item, &private, &newest],
                )
                .await?;
            for (number, (title, summary, body)) in (1_i32..).zip(versions) {
                transaction
                    .execute(
                        "INSERT INTO reports.report_version (report_id, version, agent_id, title, summary, body)
                         VALUES ($1, $2, $3, $4, $5, $6)",
                        &[&id, &number, &agent, title, summary, body],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// The settings revisions r1, r2, ... with these settings, as the store's owner: `work.settings` is read-only to the
/// app.
pub(super) async fn revisions(database: &Database, settings: &[Value]) {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    for (rev, settings) in (1_i32..).zip(settings) {
        owner
            .execute(
                "INSERT INTO work.settings (rev, by, base, settings) VALUES ($1, $2, $3, $4)",
                &[&rev, &by, &(rev - 1), settings],
            )
            .await
            .unwrap();
    }
}

async fn refused(core: &Core, path: &str, token: &str) -> u16 {
    send(
        client()
            .get(url(core, path))
            .header("x-hermes-session-token", token),
    )
    .await
    .status
}

fn etag(headers: &HeaderMap) -> &str {
    headers["etag"].to_str().unwrap()
}

#[tokio::test]
async fn a_report_and_a_private_one_are_served_with_their_versions_and_only_to_the_token() {
    let database = support::database("contract_reports");
    agents(&database);
    let store = connect(&database).await;
    let (item, other) = (Uuid::new_v4(), Uuid::new_v4());
    report(
        &store,
        "alpha",
        "rep_000000000001",
        Some(item),
        false,
        &[
            ("Trip, draft", "A first plan.", "Take the train."),
            ("Trip", "The plan.", "Take the train, then the ferry."),
        ],
    )
    .await;
    report(
        &store,
        "beta",
        "rep_000000000002",
        Some(other),
        true,
        &[("Taxes", "What is owed.", "Private figures.")],
    )
    .await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let list = get(&core, "work", "GET /reports", "/reports").await;
    assert_eq!(list.status, 200, "{}", list.body);
    let reports = list.json()["reports"].as_array().unwrap().clone();
    let listed: Vec<(&str, &str, bool, i64)> = reports
        .iter()
        .map(|report| {
            (
                report["id"].as_str().unwrap(),
                report["title"].as_str().unwrap(),
                report["private"].as_bool().unwrap(),
                report["version"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("rep_000000000002", "Taxes", true, 1),
            ("rep_000000000001", "Trip", false, 2),
        ]
    );
    assert_eq!(reports[1]["item_id"], item.to_string());
    assert_eq!(reports[1]["agent"], "alpha");
    assert!(reports[1].get("body").is_none());

    let path = format!("/reports?item={item}");
    let filtered = get(&core, "work", "GET /reports", &path).await;
    let filtered = filtered.json()["reports"].as_array().unwrap().clone();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], "rep_000000000001");

    let newest = get(
        &core,
        "work",
        "GET /reports/{id}",
        "/reports/rep_000000000001",
    )
    .await;
    assert_eq!(newest.status, 200, "{}", newest.body);
    let newest = newest.json();
    assert_eq!(newest["body"], "Take the train, then the ferry.");
    assert_eq!(newest["shownVersion"], 2);
    assert_eq!(newest["version"], 2);
    let versions = newest["versions"].as_array().unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|version| version["version"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2]
    );

    let first = get(
        &core,
        "work",
        "GET /reports/{id}",
        "/reports/rep_000000000001?version=1",
    )
    .await;
    let first = first.json();
    assert_eq!(first["body"], "Take the train.");
    assert_eq!(first["title"], "Trip, draft");
    assert_eq!(first["shownVersion"], 1);
    assert_eq!(first["version"], 2);

    let private = get(
        &core,
        "work",
        "GET /reports/{id}",
        "/reports/rep_000000000002",
    )
    .await;
    assert_eq!(private.status, 200, "{}", private.body);
    assert_eq!(private.json()["body"], "Private figures.");

    for (path, status, code) in [
        ("/reports/rep_0000000000ff", 404, "unknown_report"),
        ("/reports/rep_000000000001?version=3", 404, "unknown_report"),
        (
            "/reports/rep_000000000001?version=0",
            400,
            "invalid_version",
        ),
        (
            "/reports/rep_000000000001?version=one",
            400,
            "invalid_version",
        ),
    ] {
        let answer = get(&core, "work", "GET /reports/{id}", path).await;
        assert_eq!(answer.status, status, "{path}");
        assert_eq!(answer.json()["error"]["code"], code, "{path}");
    }

    for path in ["/reports", "/reports/rep_000000000002"] {
        assert_eq!(refused(&core, path, "another-token").await, 401, "{path}");
    }
}

#[tokio::test]
async fn the_settings_start_at_r0_and_then_read_as_their_newest_revision() {
    let database = support::database("contract_settings");
    agents(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let start = get(&core, "settings", "GET /work/settings", "/work/settings").await;
    assert_eq!(start.status, 200, "{}", start.body);
    let start = start.json();
    assert_eq!(
        start["revision"],
        json!({"id": "r0", "at": null, "by": null, "base": null})
    );
    assert_eq!(start["settings"], json!({}));
    assert_eq!(start["writable"], false);
    assert_eq!(start["warnings"], json!([]));
    let history = get(
        &core,
        "settings",
        "GET /work/settings/history",
        "/work/settings/history",
    )
    .await;
    assert_eq!(history.json()["revisions"], json!([]));

    let first = json!({"worker": {"default_runner": "claude"}});
    let second = json!({"worker": {
        "default_runner": "codex",
        "runners": {"codex": {"type": "command"}, "gemini": {"type": "command", "on": false}},
        "routing": [
            {"name": "large", "runner": "codex", "when": {"size": ["L"]}},
            {"name": "docs-off", "runner": "gemini", "when": {"labels_any": ["docs"]}},
            {"name": "docs", "runner": "claude", "when": {"labels_any": ["docs"]}},
        ],
    }});
    revisions(&database, &[first.clone(), second.clone()]).await;

    let read = get(&core, "settings", "GET /work/settings", "/work/settings").await;
    let tag = etag(&read.headers).to_owned();
    assert!(tag.starts_with("\"r2-"), "{tag}");
    let view = read.json();
    assert_eq!(view["revision"]["id"], "r2");
    assert_eq!(view["revision"]["base"], "r1");
    assert_eq!(view["settings"], second);
    let again = send(
        client()
            .get(url(&core, "/work/settings"))
            .header("x-hermes-session-token", TOKEN)
            .header("if-none-match", &tag),
    )
    .await;
    assert_eq!(again.status, 304);

    let history = get(
        &core,
        "settings",
        "GET /work/settings/history",
        "/work/settings/history",
    )
    .await;
    let lines = history.json()["revisions"].as_array().unwrap().clone();
    let revs: Vec<&str> = lines
        .iter()
        .map(|line| line["rev"].as_str().unwrap())
        .collect();
    assert_eq!(revs, ["r2", "r1"]);

    let one = get(
        &core,
        "settings",
        "GET /work/settings/history/{rev}",
        "/work/settings/history/r1",
    )
    .await;
    assert_eq!(one.json()["settings"], first);
    assert_eq!(one.json()["revision"]["id"], "r1");

    for (path, status, code) in [
        ("/work/settings/history/r9", 404, "unknown_revision"),
        ("/work/settings/history?limit=0", 400, "invalid_limit"),
    ] {
        let operation = if path.contains('?') {
            "GET /work/settings/history"
        } else {
            "GET /work/settings/history/{rev}"
        };
        let answer = get(&core, "settings", operation, path).await;
        assert_eq!(answer.status, status, "{path}");
        assert_eq!(answer.json()["error"]["code"], code, "{path}");
    }

    let route = async |body: Value| {
        let answer = send(
            client()
                .post(url(&core, "/work/settings/route"))
                .header("x-hermes-session-token", TOKEN)
                .json(&body),
        )
        .await;
        answer.conforms("settings", "POST /work/settings/route");
        answer
    };
    let picked = |answer: &super::Answer| {
        let view = answer.json();
        (
            view["runner"].clone(),
            view["rule"].clone(),
            view["matched"].clone(),
        )
    };
    let large = route(json!({"labels": [], "size": "L"})).await;
    assert_eq!(
        picked(&large),
        (json!("codex"), json!("large"), json!(true))
    );
    // The first docs rule names a runner that is off, so the second wins.
    let docs = route(json!({"labels": ["docs"], "size": "S"})).await;
    assert_eq!(picked(&docs), (json!("claude"), json!("docs"), json!(true)));
    let none = route(json!({"labels": ["bug"], "size": null})).await;
    assert_eq!(picked(&none), (json!("codex"), json!(null), json!(false)));
    for body in [json!({"labels": "docs"}), json!({"size": "XL"}), json!([])] {
        let answer = route(body).await;
        assert_eq!(answer.status, 400);
        assert_eq!(answer.json()["error"]["code"], "invalid_route");
    }
}
