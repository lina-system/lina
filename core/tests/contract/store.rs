//! The reads of the reports and the settings, which rows of the store hold: what each shows, what each refuses.

use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::NoTls;
use uuid::Uuid;

use super::{
    again_is_304, arr, assert_err, check, client, eq, etag_of, get, get_ok, mapv, post, send, seq,
    setup_core, table, url,
};
use crate::{server::Core, support::Database};

type Version = (&'static str, &'static str, &'static str);

pub(super) async fn report(
    store: &Store,
    agent: &str,
    id: &str,
    item: Option<Uuid>,
    private: bool,
    versions: &[Version],
) {
    let (owner, item, (title, summary, _), newest) = (
        AgentId::new(agent),
        item.map(|i| i.to_string()),
        versions.last().unwrap(),
        i32::try_from(versions.len()).unwrap(),
    );
    store.scoped(&owner, async |tx| {
        tx.execute("INSERT INTO goals.reports (report_id, agent_id, title, summary, goal, private, version) VALUES ($1, $2, $3, $4, $5, $6, $7)", &[&id, &agent, title, summary, &item, &private, &newest]).await?;
        for (n, (t, s, b)) in (1_i32..).zip(versions) {
            tx.execute("INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body) VALUES ($1, $2, $3, $4, $5, $6)", &[&id, &n, &agent, t, s, b]).await?;
        }
        Ok(())
    }).await.unwrap();
}

/// Evidence on `todo` from one stored channel message, written as the store's owner: no agent writes it.
pub(super) async fn evidence(database: &Database, todo: Uuid) {
    let (owner, conn) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let sql = "WITH account AS (
            INSERT INTO memory.channel_accounts (channel, key, read_since)
            VALUES ('mail', 'rin@example.test', now()) RETURNING account_id),
        room AS (
            INSERT INTO memory.channel_rooms (account_id, key)
            SELECT account_id, 'lease' FROM account RETURNING room_id, account_id),
        message AS (
            INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
            SELECT room_id, 'sent', account_id, now(), 'Attached is the signed lease.', true FROM room
            RETURNING message_id)
        INSERT INTO goals.todo_evidence (todo_id, kind, source, line, agent)
        SELECT $1, 'sent_mail', message_id, 'The signed lease went out.', 'alpha' FROM message";
    owner.execute(sql, &[&todo]).await.unwrap();
}

pub(super) async fn revisions(database: &Database, settings: &[Value]) {
    let (owner, conn) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    for (rev, s) in (1_i32..).zip(settings) {
        owner
            .execute(
                "INSERT INTO public.settings (rev, by, base, settings) VALUES ($1, $2, $3, $4)",
                &[&rev, &by, &(rev - 1), s],
            )
            .await
            .unwrap();
    }
}

async fn refused(core: &Core, path: &str, token: &str) -> u16 {
    send(client().get(url(core, path)).header("x-lina-token", token))
        .await
        .status
}

#[tokio::test]
async fn a_report_and_a_private_one_are_served_with_their_versions_and_only_to_the_token() {
    let (_db, store, _m, core) = setup_core("contract_reports", vec![]).await;
    let (item, other) = (Uuid::new_v4(), Uuid::new_v4());
    seq! {
        report(&store, "alpha", "rep_000000000001", Some(item), false, &[("Trip, draft", "A first plan.", "Take the train."), ("Trip", "The plan.", "Take the train, then the ferry.")]).await;
        report(&store, "beta", "rep_000000000002", Some(other), true, &[("Taxes", "What is owed.", "Private figures.")]).await;
    }
    let r_body = get_ok(&core, "GET /reports", "/reports").await;
    let reports = arr(&r_body["reports"]);
    let listed = mapv(reports, |r| {
        (
            r["id"].as_str().unwrap(),
            r["title"].as_str().unwrap(),
            r["private"].as_bool().unwrap(),
            r["version"].as_i64().unwrap(),
        )
    });
    let f_body = get_ok(&core, "GET /reports", &format!("/reports?item={item}")).await;
    let filtered = arr(&f_body["reports"]);
    let newest = get_ok(&core, "GET /reports/{id}", "/reports/rep_000000000001").await;
    let first = get_ok(
        &core,
        "GET /reports/{id}",
        "/reports/rep_000000000001?version=1",
    )
    .await;
    seq! {
        eq! { listed => [("rep_000000000002", "Taxes", true, 1), ("rep_000000000001", "Trip", false, 2)]; reports[1].get("body").is_none() => true; filtered.len() => 1; filtered[0]["id"] => "rep_000000000001"; mapv(arr(&newest["versions"]), |v| v["version"].as_i64().unwrap()) => [1, 2]; get_ok(&core, "GET /reports/{id}", "/reports/rep_000000000002").await["body"] => "Private figures."; }
        check!(reports[1]; "item_id" => item.to_string(), "agent" => "alpha");
        check!(newest; "body" => "Take the train, then the ferry.", "shownVersion" => 2, "version" => 2);
        check!(first; "body" => "Take the train.", "title" => "Trip, draft", "shownVersion" => 1, "version" => 2);
        table! { |(path, st, code)| { assert_err(&get(&core, "GET /reports/{id}", path).await, st, code); }; ("/reports/rep_0000000000ff", 404, "unknown_report"); ("/reports/rep_000000000001?version=3", 404, "unknown_report"); ("/reports/rep_000000000001?version=0", 400, "invalid_version"); ("/reports/rep_000000000001?version=one", 400, "invalid_version"); }
        table! { |path| { assert_eq!(refused(&core, path, "another-token").await, 401, "{path}"); }; "/reports"; "/reports/rep_000000000002"; }
    }
}

pub(super) async fn picture(store: &Store, id: &str, version: i32, bytes: &[u8]) {
    store.scoped(&AgentId::new("alpha"), async |tx| {
        tx.execute("INSERT INTO goals.report_images (report_id, version, agent_id, position, media, bytes) VALUES ($1, $2, 'alpha', 0, 'image/png', $3)", &[&id, &version, &bytes]).await?;
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn report_images_follow_the_visible_version_and_require_the_report_token() {
    const OP: &str = "GET /reports/{id}/images/{position}";
    let (db, store, _m, core) = setup_core("contract_report_images", vec![]).await;
    let id = "rep_000000000001";
    let path = "/reports/rep_000000000001/images/0";
    report(
        &store,
        "alpha",
        id,
        None,
        true,
        &[
            ("Draft", "First", "![map](images/0)"),
            ("Map", "Second", "![map](images/0)"),
        ],
    )
    .await;
    picture(&store, id, 1, b"first").await;
    assert_err(&get(&core, OP, path).await, 404, "unknown_image");
    picture(&store, id, 2, b"second").await;
    let newest = get(&core, OP, path).await;
    assert_eq!(newest.status, 200);
    assert_eq!(newest.headers["content-type"], "image/png");
    assert_eq!(newest.body, "second");
    assert_eq!(
        get(&core, OP, &format!("{path}?version=1")).await.body,
        "first"
    );
    for version in ["", "?version=1", "?version=2"] {
        let image = format!("{path}{version}");
        assert_eq!(refused(&core, &image, "another-token").await, 401);
        assert_eq!(send(client().get(url(&core, &image))).await.status, 401);
    }
    for missing in [
        "/reports/rep_0000000000ff/images/0",
        "/reports/rep_000000000001/images/1",
        "/reports/rep_000000000001/images/bad",
        "/reports/rep_000000000001/images/0?version=3",
    ] {
        assert_err(&get(&core, OP, missing).await, 404, "unknown_image");
    }
    assert_err(
        &get(&core, OP, &format!("{path}?version=0")).await,
        400,
        "invalid_version",
    );
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner.execute("INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body) VALUES ($1, 3, 'alpha', 'Note', 'No map', 'Text only.')", &[&id]).await.unwrap();
    owner
        .execute(
            "UPDATE goals.reports SET version = 3 WHERE report_id = $1",
            &[&id],
        )
        .await
        .unwrap();
    assert_err(&get(&core, OP, path).await, 404, "unknown_image");
    for (version, expected) in [(1, "first"), (2, "second")] {
        assert_eq!(
            get(&core, OP, &format!("{path}?version={version}"))
                .await
                .body,
            expected
        );
    }
    owner.execute("UPDATE goals.reports SET desk_file_id = 'map', desk_path = 'map.md', desk_state = 'denied' WHERE report_id = $1", &[&id]).await.unwrap();
    for version in ["", "?version=1", "?version=2"] {
        assert_err(
            &get(&core, OP, &format!("{path}{version}")).await,
            404,
            "unknown_image",
        );
        assert_err(
            &get(
                &core,
                "GET /reports/{id}",
                &format!("/reports/{id}{version}"),
            )
            .await,
            404,
            "unknown_report",
        );
    }
}

#[tokio::test]
async fn the_settings_start_at_r0_and_then_read_as_their_newest_revision() {
    let (db, _s, _m, core) = setup_core("contract_settings", vec![]).await;
    let start = get_ok(&core, "GET /settings", "/settings").await;
    let unset = post(
        &core,
        "POST /settings/route",
        "/settings/route",
        json!({"labels": [], "size": null}),
    )
    .await
    .json();
    check!(unset; "runner" => "lina-engine", "rule" => Value::Null, "matched" => false);
    let first = json!({"worker": {"default_runner": "claude"}});
    let second = json!({"worker": {"default_runner": "codex", "runners": {"codex": {"type": "command"}, "gemini": {"type": "command", "on": false}}, "routing": [{"name": "large", "runner": "codex", "when": {"size": ["L"]}}, {"name": "docs-off", "runner": "gemini", "when": {"labels_any": ["docs"]}}, {"name": "docs", "runner": "claude", "when": {"labels_any": ["docs"]}}]}});
    seq! {
        eq! { start["revision"] => json!({"id": "r0", "at": null, "by": null, "base": null}); get_ok(&core, "GET /settings/history", "/settings/history").await["revisions"] => json!([]); }
        check!(start; "settings" => json!({}), "writable" => false, "warnings" => json!([]));
        revisions(&db, &[first.clone(), second.clone()]).await;
    }
    let read = get(&core, "GET /settings", "/settings").await;
    let (tag, view) = (etag_of(&read).to_owned(), read.json());
    let history = get_ok(&core, "GET /settings/history", "/settings/history").await;
    let one = get_ok(&core, "GET /settings/history/{rev}", "/settings/history/r1").await;
    seq! {
        assert!(tag.starts_with("\"r2-"), "{tag}"); check!(view["revision"]; "id" => "r2", "base" => "r1"); assert_eq!(view["settings"], second);
        again_is_304(&core, "GET /settings", "/settings", &tag).await;
        eq! { mapv(arr(&history["revisions"]), |l| l["rev"].as_str().unwrap().to_owned()) => ["r2", "r1"]; one["settings"] => first; one["revision"]["id"] => "r1"; }
        table! { |(op, path, st, code)| { assert_err(&get(&core, op, path).await, st, code); }; ("GET /settings/history/{rev}", "/settings/history/r9", 404, "unknown_revision"); ("GET /settings/history", "/settings/history?limit=0", 400, "invalid_limit"); }
        table! { |(body, r, rule, m)| { let v = post(&core, "POST /settings/route", "/settings/route", body).await.json(); check!(v; "runner" => r, "rule" => rule, "matched" => m); }; (json!({"labels": [], "size": "L"}), json!("lina-engine"), json!("large"), true); (json!({"labels": ["docs"], "size": "S"}), json!("lina-engine"), json!("docs"), true); (json!({"labels": ["bug"], "size": null}), json!("lina-engine"), Value::Null, false); }
        table! { |body| { assert_err(&post(&core, "POST /settings/route", "/settings/route", body).await, 400, "invalid_route"); }; json!({"labels": "docs"}); json!({"size": "XL"}); json!([]); }
    }
}
