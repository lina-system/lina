//! The route behind the nodes screen's join button: `POST /nodes/invites`.

use reqwest::Method;
use serde_json::{Value, json};

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS};
use crate::support::Database;
use crate::{api_json, db_init, owner, start_gated};

struct Served {
    db: Database,
    core: Core,
    _magpie: Magpie,
}

impl Served {
    async fn start(name: &str, keeper: bool) -> Self {
        let db = db_init(name, &["alpha"]);
        if keeper {
            db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
        }
        let magpie = Magpie::start(Vec::new());
        let (core, _) = start_gated(&db, &magpie, name);
        Self {
            db,
            core,
            _magpie: magpie,
        }
    }

    async fn press(&self, from: Option<&str>, body: &Value) -> (u16, Value) {
        api_json(&self.core, Method::POST, "/nodes/invites", from, Some(body)).await
    }

    async fn join(&self, code: &str) -> (u16, Value) {
        api_json(
            &self.core,
            Method::POST,
            "/node/join",
            None,
            Some(&json!({"code": code})),
        )
        .await
    }

    async fn nodes(&self) -> Vec<Value> {
        let (status, read) = api_json(&self.core, Method::GET, "/nodes", None, None).await;
        eq! { status, 200, "{read}" };
        read["nodes"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn the_button_answers_a_code_that_joins_once_and_names_the_node_before_it_joins() {
    let s = Served::start("node_invite_code", true).await;
    let (status, invite) = s
        .press(Some(OWNER_ADDRESS), &json!({"name": "  box  "}))
        .await;
    eq! { status, 200, "{invite}" };
    let mut keys: Vec<_> = invite.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    eq! { keys, ["code", "expires_in", "name"] };
    eq! { (&invite["name"], &invite["expires_in"]), (&json!("box"), &json!(600)) };
    let code = invite["code"].as_str().unwrap();

    let waiting = s.nodes().await;
    eq! { waiting.len(), 1 };
    eq! { (&waiting[0]["name"], &waiting[0]["keeper"], &waiting[0]["joined"]), (&json!("box"), &json!("alpha"), &json!(false)) };

    let (status, joined) = s.join(code).await;
    eq! { status, 200, "{joined}" };
    ok! { joined["token"].as_str().is_some_and(|t| !t.is_empty()), "{joined}" };
    let (status, again) = s.join(code).await;
    eq! { (status, &again["error"]["code"]), (401, &json!("bad_code")) };
    eq! { s.nodes().await[0]["joined"], true };
}

#[tokio::test]
async fn pressing_again_replaces_an_unused_code_and_a_name_that_joined_is_refused() {
    let s = Served::start("node_invite_again", true).await;
    let first = s
        .press(Some(OWNER_ADDRESS), &json!({"name": "box"}))
        .await
        .1;
    let first = first["code"].as_str().unwrap().to_owned();

    // The first code ran out unused: the name must not be stranded.
    owner(&s.db)
        .await
        .execute(
            "UPDATE public.nodes SET join_until = now() - interval '1 second' WHERE name = 'box'",
            &[],
        )
        .await
        .unwrap();
    let (status, second) = s.press(Some(OWNER_ADDRESS), &json!({"name": "box"})).await;
    eq! { status, 200, "{second}" };
    let second = second["code"].as_str().unwrap().to_owned();
    ok! { first != second, "a new code each press" };
    eq! { s.nodes().await.len(), 1 };

    // A third press while the second still holds replaces it: only the newest code joins.
    let third = s
        .press(Some(OWNER_ADDRESS), &json!({"name": "box"}))
        .await
        .1;
    let third = third["code"].as_str().unwrap().to_owned();
    eq! { s.join(&first).await.0, 401 };
    eq! { s.join(&second).await.0, 401 };
    eq! { s.join(&third).await.0, 200 };

    let (status, taken) = s.press(Some(OWNER_ADDRESS), &json!({"name": "box"})).await;
    eq! { (status, &taken["error"]["code"]), (409, &json!("node_exists")) };
    eq! { s.nodes().await.len(), 1 };
}

#[tokio::test]
async fn only_the_owners_device_presses_the_button_with_a_name_and_an_agent_to_keep_the_node() {
    let s = Served::start("node_invite_refused", true).await;
    for from in [Some(OTHER_ADDRESS), None] {
        let (status, refused) = s.press(from, &json!({"name": "box"})).await;
        eq! { (status, &refused["error"]["code"]), (403, &json!("not_owner_device")) };
    }
    for body in [
        json!({}),
        json!({"name": "   "}),
        json!({"name": "x".repeat(65)}),
    ] {
        let (status, refused) = s.press(Some(OWNER_ADDRESS), &body).await;
        eq! { (status, &refused["error"]["code"]), (400, &json!("invalid_name")), "{body}" };
    }
    eq! { s.nodes().await.len(), 0 };

    let bare = Served::start("node_invite_no_keeper", false).await;
    let (status, refused) = bare
        .press(Some(OWNER_ADDRESS), &json!({"name": "box"}))
        .await;
    eq! { (status, &refused["error"]["code"]), (409, &json!("no_keeper")) };
    eq! { bare.nodes().await.len(), 0 };
}

#[tokio::test]
async fn only_the_owner_can_revoke_a_node_or_replace_an_unused_code() {
    let s = Served::start("node_revoke", true).await;
    let change = async |from: Option<&str>, body: Value| {
        api_json(
            &s.core,
            Method::POST,
            "/nodes/box/remove",
            from,
            Some(&body),
        )
        .await
    };
    for (from, status, code) in [
        (Some(OTHER_ADDRESS), 403, "not_owner_device"),
        (None, 403, "not_owner_device"),
        (Some(OWNER_ADDRESS), 404, "node_not_found"),
    ] {
        for renew in [false, true] {
            let (got, body) = change(from, json!({"renew":renew})).await;
            assert_eq!(got, status);
            assert_eq!(body["error"]["code"], code);
            assert!(body["error"]["message"].is_string());
        }
    }
    let owner = Some(OWNER_ADDRESS);
    let (_, first) = s.press(owner, &json!({"name":"box"})).await;
    for bad in [
        json!({"renew":"true"}),
        json!({"renwe":true}),
        json!([]),
        json!(null),
    ] {
        assert_eq!(change(owner, bad).await.0, 400);
    }
    let (status, second) = change(owner, json!({"renew":true})).await;
    assert_eq!(status, 200);
    assert_eq!(second["recovered_runs"], 0);
    assert_eq!(s.join(first["code"].as_str().unwrap()).await.0, 401);
    let (status, removed) = change(owner, json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(removed["recovered_runs"], 0);
    assert_eq!(
        s.join(second["invite"]["code"].as_str().unwrap()).await.0,
        401
    );
    assert_eq!(change(owner, json!({"renew":true})).await.0, 404);
    assert!(s.nodes().await.is_empty());
}

#[tokio::test]
async fn a_removed_name_can_be_invited_again_without_reopening_the_old_node() {
    let s = Served::start("node_invite_reuse", true).await;
    let device = Some(OWNER_ADDRESS);
    let invite = async || {
        let (status, reply) = s.press(device, &json!({"name":"box"})).await;
        assert_eq!(status, 200, "{reply}");
        reply["code"].as_str().unwrap().to_owned()
    };
    let (status, old) = s.join(&invite().await).await;
    assert_eq!(status, 200);
    let removed = api_json(
        &s.core,
        Method::POST,
        "/nodes/box/remove",
        device,
        Some(&json!({})),
    )
    .await;
    assert_eq!(removed.0, 200);
    let pending = invite().await;
    let current = invite().await;
    assert_eq!(s.join(&pending).await.0, 401);
    let (status, new) = s.join(&current).await;
    assert_eq!(status, 200);
    assert_ne!(old["node"], new["node"]);
    assert_eq!(s.nodes().await.len(), 1);
    let (status, taken) = s.press(device, &json!({"name":"box"})).await;
    assert_eq!(status, 409);
    assert_eq!(taken["error"]["code"], "node_exists");
}

#[tokio::test]
async fn only_the_owner_can_edit_a_node_and_invalid_edits_leave_it_unchanged() {
    let s = Served::start("node_edit_errors", true).await;
    let device = Some(OWNER_ADDRESS);
    for name in ["box", "desk"] {
        assert_eq!(s.press(device, &json!({"name":name})).await.0, 200);
    }
    let edit = async |from: Option<&str>, path: &str, body: Value| {
        api_json(&s.core, Method::PATCH, path, from, Some(&body)).await
    };
    let before = s.nodes().await;
    for from in [None, Some(OTHER_ADDRESS)] {
        let (status, error) = edit(from, "/nodes/box", json!({"name":"other"})).await;
        assert_eq!(status, 403);
        assert_eq!(error["error"]["code"], "not_owner_device");
    }
    for (body, status, code) in [
        (json!({}), 400, "invalid_request"),
        (json!({"name":"new", "typo":"x"}), 400, "invalid_request"),
        (json!({"name":null}), 400, "invalid_request"),
        (json!({"keeper":true}), 400, "invalid_request"),
        (json!({"os_only":"true"}), 400, "invalid_request"),
        (json!({"name":"  "}), 400, "invalid_name"),
        (json!({"name":"x".repeat(65)}), 400, "invalid_name"),
        (
            json!({"name":"new", "keeper":"absent"}),
            400,
            "invalid_keeper",
        ),
        (json!({"name":" desk "}), 409, "node_exists"),
    ] {
        let (got, error) = edit(device, "/nodes/box", body).await;
        assert_eq!(got, status);
        assert_eq!(error["error"]["code"], code);
    }
    assert_eq!(s.nodes().await, before);
    let (status, changed) = edit(device, "/nodes/box", json!({"name":"invites"})).await;
    assert_eq!(status, 200);
    assert_eq!(
        changed,
        json!({"name":"invites", "keeper":"alpha", "os_only":false})
    );
    let (status, error) = edit(device, "/nodes/box", json!({"keeper":"alpha"})).await;
    assert_eq!(status, 404);
    assert_eq!(error["error"]["code"], "node_not_found");
    let (status, kept) = edit(device, "/nodes/invites", json!({"keeper":"alpha"})).await;
    assert_eq!(status, 200);
    assert_eq!(kept, changed);
    let (status, restricted) = edit(device, "/nodes/invites", json!({"os_only":true})).await;
    assert_eq!(status, 200);
    assert_eq!(
        restricted,
        json!({"name":"invites", "keeper":"alpha", "os_only":true})
    );
    let invites_row = s
        .nodes()
        .await
        .into_iter()
        .find(|n| n["name"] == "invites")
        .unwrap();
    assert_eq!(invites_row["osOnly"], json!(true));
    let (status, relaxed) = edit(device, "/nodes/invites", json!({"os_only":false})).await;
    assert_eq!(status, 200);
    assert_eq!(
        relaxed,
        json!({"name":"invites", "keeper":"alpha", "os_only":false})
    );
}

#[tokio::test]
async fn only_the_owner_can_probe_and_only_a_joined_node() {
    let s = Served::start("node_probe_owner", true).await;
    let probe = async |from: Option<&str>| {
        api_json(&s.core, Method::POST, "/nodes/box/probe", from, None).await
    };
    for (from, status, code) in [
        (Some(OTHER_ADDRESS), 403, "not_owner_device"),
        (None, 403, "not_owner_device"),
        (Some(OWNER_ADDRESS), 404, "node_not_found"),
    ] {
        let (got, body) = probe(from).await;
        assert_eq!(got, status);
        assert_eq!(body["error"]["code"], code);
    }
    let owner = Some(OWNER_ADDRESS);
    assert_eq!(s.press(owner, &json!({"name": "box"})).await.0, 200);
    let (status, body) = probe(owner).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"]["code"], "node_not_joined");
    let removed = api_json(
        &s.core,
        Method::POST,
        "/nodes/box/remove",
        owner,
        Some(&json!({})),
    )
    .await;
    assert_eq!(removed.0, 200);
    let (status, body) = probe(owner).await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], "node_not_found");
}
