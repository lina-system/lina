//! Integration tests for #679 without requiring the external engine binary:
//! queued message edit holds (hold/save/cancel, idempotency, conflict checks, RLS, dispatch blocking)
//! and windowed talk history `references` side-map + `/api/lina/events` propagation.

use std::sync::OnceLock;
use std::time::Duration;

use futures_util::StreamExt as _;
use lina_core::Tools;
use lina_core::intake::{self, IntakeConfig, IntakeRequest, Source};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::permissions::redact::SECRET;
use lina_core::store::{AgentId, Store};
use lina_core::talk::{TestServices, Turn, presend};
use lina_mock_magpie as magpie;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

use server::{Core, TOKEN};
use support::Database;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn client() -> reqwest::Client {
    lina_core::http_client::builder()
        .no_proxy()
        .default_headers(support::client_headers("web"))
        .build()
        .unwrap()
}

fn talk_validator(schema_ref: &str) -> jsonschema::Validator {
    let contract: Value =
        serde_norway::from_str(include_str!("../../contracts/openapi/talk.yaml")).unwrap();
    let schema = json!({"$ref": schema_ref, "components": contract["components"]});
    jsonschema::draft7::new(&schema).unwrap()
}

fn nullable(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(nullable).collect()),
        Value::Object(members) => {
            let null = members.get("nullable") == Some(&json!(true));
            let mut out: serde_json::Map<String, Value> = members
                .into_iter()
                .filter(|(k, _)| k != "nullable")
                .map(|(k, v)| (k, nullable(v)))
                .collect();
            if let Some(kind) = out.get_mut("type").filter(|_| null) {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn history_validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../contracts/openapi/talk.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/AgentTalkHistory",
            "components": nullable(contract["components"].clone())
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

async fn setup(name: &str) -> (Database, Store, magpie::Magpie, Core) {
    let db = support::database(name);
    db.lina_core(&["agent", "set", "alpha", "--model", "picky"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    db.lina_core(&["agent", "set", "beta", "--model", "picky"]);
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let magpie = magpie::Magpie::start(vec![]);
    let core = Core::start(&db, &magpie);
    (db, store, magpie, core)
}

async fn seed_app_conversation(store: &Store, agent: &str) -> Uuid {
    let agent_id = AgentId::new(agent);
    store
        .scoped(&agent_id, async |tx| {
            let existing = tx
                .query_opt(
                    "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
                    &[&agent],
                )
                .await?;
            if let Some(row) = existing {
                return Ok(row.get(0));
            }
            let id = Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, $2, 'app', 'sys')",
                &[&id, &agent],
            )
            .await?;
            Ok(id)
        })
        .await
        .unwrap()
}

async fn seed_turn_message(
    store: &Store,
    agent: &str,
    conv: Uuid,
    state: &str,
    role: &str,
    content: &str,
    native: Value,
) -> (Uuid, i64, String) {
    let agent_id = AgentId::new(agent);
    let turn_id = Uuid::new_v4();
    let uid = format!("agent:{agent}:{}", turn_id.simple());
    let conv_s = conv.to_string();
    let speaker = if role == "user" { "owner" } else { "agent" };
    let msg_id: i64 = store
        .scoped(&agent_id, async |tx| {
            tx.execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, $4, 'picky', 'medium')",
                &[&turn_id, &agent, &conv, &state],
            )
            .await?;
            let row = tx
                .query_one(
                    "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
                     VALUES ($1, 'agent', $2, $3, $3, $4, $5, $6, 'agent', $7, 'sha', now(), $8)
                     RETURNING message_id",
                    &[&uid, &agent, &conv_s, &turn_id, &role, &speaker, &content, &native],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap();
    (turn_id, msg_id, uid)
}

async fn seed_item_card(store: &Store, agent: &str, conv: Uuid, item_id: Uuid) -> String {
    let agent_id = AgentId::new(agent);
    let uid = format!("core:{agent}:{}", Uuid::new_v4().simple());
    let conv_s = conv.to_string();
    let native = json!({"ref": {"kind": "item", "id": item_id.to_string()}});
    store
        .scoped(&agent_id, async |tx| {
            tx.execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'core', $2, $3, $3, 'assistant', 'agent', '', 'sha', now(), $4)",
                &[&uid, &agent, &conv_s, &native],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    uid
}

async fn post_edit(
    core: &Core,
    agent: &str,
    msg: &str,
    op: &str,
    body: Value,
) -> reqwest::Response {
    client()
        .post(format!(
            "{}/{agent}/talk/messages/{msg}/edit/{op}",
            core.agents
        ))
        .header("x-lina-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn ws_connect(core: &Core) -> (Socket, String) {
    let api = core.agents.trim_end_matches("/agents");
    let ticket: Value = client()
        .post(format!("{api}/events/ticket"))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let t = ticket["ticket"].as_str().unwrap();
    let ws_url = api.replacen("http://", "ws://", 1);
    let mut req = format!("{ws_url}/events?ticket={t}")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("x-lina-client", HeaderValue::from_static("web"));
    let (mut socket, _) = connect_async(req).await.unwrap();
    let first: Value = next_ws_json(&mut socket).await;
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    (socket, cursor)
}

async fn next_ws_json(socket: &mut Socket) -> Value {
    let msg = timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("timed out waiting for /events frame")
        .unwrap()
        .unwrap();
    let Message::Text(text) = msg else {
        panic!("expected text frame on /events, got {msg:?}");
    };
    serde_json::from_str(&text).unwrap()
}

async fn wait_talk_event(socket: &mut Socket, agent: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            let msg = next_ws_json(socket).await;
            if let Some(events) = msg["events"].as_array()
                && events
                    .iter()
                    .any(|e| e["source"] == "talk" && e["kind"] == "message" && e["id"] == agent)
            {
                return;
            }
        }
    })
    .await
    .expect("timed out waiting for talk/message event");
}

#[tokio::test]
async fn queued_edit_hold_save_cancel_idempotency_conflicts_and_rls() {
    let (_db, store, _magpie, core) = setup("talk_queued_edits_lifecycle").await;
    let edit_validator = talk_validator("#/components/schemas/QueuedEditResult");
    let conv_a = seed_app_conversation(&store, "alpha").await;
    let conv_b = seed_app_conversation(&store, "beta").await;
    let (turn_save, _, msg_save) = seed_turn_message(
        &store,
        "alpha",
        conv_a,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:00 UTC]\n\nOriginal draft",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original draft"}]}}),
    )
    .await;
    let (turn_cancel, _, msg_cancel) = seed_turn_message(
        &store,
        "alpha",
        conv_a,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:01 UTC]\n\nKeep me",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Keep me"}]}}),
    )
    .await;
    let (_, _, msg_complete) = seed_turn_message(
        &store,
        "alpha",
        conv_a,
        "complete",
        "user",
        "[LINA app 2026-12-21 09:00 UTC]\n\nAlready ran",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Already ran"}]}}),
    )
    .await;
    let (_, _, msg_beta) = seed_turn_message(
        &store,
        "beta",
        conv_b,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:00 UTC]\n\nBeta draft",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Beta draft"}]}}),
    )
    .await;

    // Non-queued turn refuses hold.
    let r = post_edit(&core, "alpha", &msg_complete, "hold", json!({})).await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "turn_not_queued"
    );

    // Hold msg_save with an explicit edit_id; repeating with same edit_id is idempotent.
    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "hold",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let held: Value = r.json().await.unwrap();
    edit_validator.validate(&held).unwrap();
    assert_eq!(held["state"], "held");
    assert_eq!(held["edit_id"], "edit-save-1");

    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "hold",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 200);

    // Conflicting hold/save/cancel without matching edit_id are rejected.
    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "hold",
        json!({"edit_id": "other-edit"}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_held"
    );

    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "save",
        json!({"edit_id": "wrong-edit", "parts": [{"type": "text", "text": "Hijack"}]}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_conflict"
    );

    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "cancel",
        json!({"edit_id": "wrong-edit"}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_conflict"
    );

    // History marks edit_held=true without leaking edit_id.
    let hist: Value = client()
        .get(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    history_validator().validate(&hist).unwrap();
    assert!(!hist.to_string().contains("edit-save-1"));
    let entry = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == msg_save)
        .unwrap();
    assert_eq!(entry["edit_held"], true);

    // Cross-agent RLS: beta cannot see alpha's message or reuse alpha's edit_id on its own message.
    let r = post_edit(
        &core,
        "beta",
        &msg_save,
        "cancel",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 404);
    let r = post_edit(
        &core,
        "beta",
        &msg_save,
        "hold",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 404);
    let r = post_edit(
        &core,
        "beta",
        &msg_beta,
        "hold",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_id_in_use"
    );

    // Held turn refuses atomic transition from queued -> running in SQL/core.
    let alpha = AgentId::new("alpha");
    let began = store
        .scoped(&alpha, async |tx| {
            let turn = lina_core::talk::Turn::test_new(
                alpha.clone(),
                conv_a,
                turn_save,
                msg_save.clone(),
                String::new(),
                false,
            );
            lina_core::talk::test_begin(tx, &turn).await
        })
        .await
        .unwrap();
    assert!(!began, "held front-of-queue turn must not begin dispatch");

    // Save replaces text, masks secrets, releases hold in one transaction, and allows dispatch.
    let secret_msg = "Updated text with password=synthetic-secret-value";
    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "save",
        json!({"edit_id": "edit-save-1", "parts": [{"type": "text", "text": secret_msg}]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let saved: Value = r.json().await.unwrap();
    edit_validator.validate(&saved).unwrap();
    assert_eq!(saved["state"], "saved");
    assert_eq!(saved["replayed"], false);
    assert!(!saved.to_string().contains("synthetic-secret-value"));
    assert!(saved["text"].as_str().unwrap().contains(SECRET));

    // Repeated save with finished edit_id is idempotent; cancel after save is rejected.
    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "save",
        json!({"edit_id": "edit-save-1", "parts": [{"type": "text", "text": "Ignored replay"}]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let replayed: Value = r.json().await.unwrap();
    assert_eq!(replayed["state"], "saved");
    assert_eq!(replayed["replayed"], true);
    assert!(replayed["text"].as_str().unwrap().contains("Updated text"));

    let r = post_edit(
        &core,
        "alpha",
        &msg_save,
        "cancel",
        json!({"edit_id": "edit-save-1"}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_saved"
    );

    // After save releases the hold, talk::begin succeeds.
    let began_after_save = store
        .scoped(&alpha, async |tx| {
            let turn = lina_core::talk::Turn::test_new(
                alpha.clone(),
                conv_a,
                turn_save,
                msg_save.clone(),
                String::new(),
                false,
            );
            lina_core::talk::test_begin(tx, &turn).await
        })
        .await
        .unwrap();
    assert!(began_after_save);

    // Hold + cancel: repeated cancel is idempotent, save after cancel is rejected, dispatch resumes.
    let r = post_edit(&core, "alpha", &msg_cancel, "hold", json!({})).await;
    assert_eq!(r.status(), 200);
    let cancel_edit_id = r.json::<Value>().await.unwrap()["edit_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let r = post_edit(
        &core,
        "alpha",
        &msg_cancel,
        "cancel",
        json!({"edit_id": cancel_edit_id}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let cancelled: Value = r.json().await.unwrap();
    edit_validator.validate(&cancelled).unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["replayed"], false);

    let r = post_edit(
        &core,
        "alpha",
        &msg_cancel,
        "cancel",
        json!({"edit_id": cancel_edit_id}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let replayed_cancel: Value = r.json().await.unwrap();
    assert_eq!(replayed_cancel["state"], "cancelled");
    assert_eq!(replayed_cancel["replayed"], true);

    let r = post_edit(
        &core,
        "alpha",
        &msg_cancel,
        "save",
        json!({"edit_id": cancel_edit_id, "parts": [{"type": "text", "text": "Too late"}]}),
    )
    .await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "edit_cancelled"
    );

    // Mark turn_save complete so unique turns_one_running allows turn_cancel to begin.
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
                &[&turn_save],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let began_after_cancel = store
        .scoped(&alpha, async |tx| {
            let turn = lina_core::talk::Turn::test_new(
                alpha.clone(),
                conv_a,
                turn_cancel,
                msg_cancel.clone(),
                String::new(),
                false,
            );
            lina_core::talk::test_begin(tx, &turn).await
        })
        .await
        .unwrap();
    assert!(began_after_cancel);
}

#[tokio::test]
async fn windowed_history_attaches_out_of_window_references_and_events_propagate_updates_and_forget()
 {
    let (_db, store, _magpie, core) = setup("talk_windowed_refs_events").await;
    let conv = seed_app_conversation(&store, "alpha").await;
    let item_id = Uuid::new_v4();

    let (_, m1_row, m1_uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "complete",
        "user",
        "[LINA app 2026-12-21 09:00 UTC]\n\nOlder quote with password=synthetic-old-secret",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Older quote with password=synthetic-old-secret"}]}}),
    )
    .await;
    let card_uid = seed_item_card(&store, "alpha", conv, item_id).await;
    let (_, _, m2_uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "complete",
        "assistant",
        "Middle answer",
        json!({}),
    )
    .await;
    let (_, _, m3_uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "complete",
        "user",
        "[LINA app 2026-12-21 09:05 UTC]\n\nLatest reply",
        json!({
            "input": {"client": "web", "parts": [{"type": "text", "text": "Latest reply"}]},
            "reply_to": m1_uid,
            "retry_of": m1_row,
            "answers": item_id.to_string(),
        }),
    )
    .await;

    // Invalid window query returns 400.
    let bad = client()
        .get(format!("{}/alpha/talk?limit=0", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    // Fetch last 2 messages: page holds m2, m3; references holds out-of-window m1 + item card.
    let page: Value = client()
        .get(format!("{}/alpha/talk?limit=2", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    history_validator().validate(&page).unwrap();
    let page_ids: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(page_ids, [m2_uid.as_str(), m3_uid.as_str()]);
    assert_eq!(page["next_before"], m2_uid);
    let refs = page["references"].as_object().unwrap();
    assert!(
        refs.contains_key(&m1_uid),
        "missing reply_to/retry_of ref: {refs:?}"
    );
    assert!(
        refs.contains_key(&card_uid),
        "missing item card ref: {refs:?}"
    );
    assert!(
        !refs.contains_key(&m2_uid),
        "in-window row must not duplicate in references"
    );
    assert!(!refs[&m1_uid].to_string().contains("synthetic-old-secret"));
    assert!(refs[&m1_uid]["text"].as_str().unwrap().contains(SECRET));

    // Cursor pagination before next_before returns the older entries.
    let older: Value = client()
        .get(format!(
            "{}/alpha/talk?limit=2&before={}",
            core.agents, m2_uid
        ))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let older_ids: Vec<&str> = older["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(older_ids, [card_uid.as_str(), m1_uid.as_str()]);
    assert!(older.get("references").is_none());

    // Subscribe on /api/lina/events and verify update & forget propagate cleanly.
    let (mut socket, _) = ws_connect(&core).await;
    let alpha = AgentId::new("alpha");
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "UPDATE talk.messages SET content = '[LINA app 2026-12-21 09:00 UTC]\n\nEdited older quote' WHERE uid = $1",
                &[&m1_uid],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    wait_talk_event(&mut socket, "alpha").await;

    let after_update: Value = client()
        .get(format!("{}/alpha/talk?limit=2", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        after_update["references"][&m1_uid]["content"]
            .as_str()
            .unwrap()
            .contains("Edited older quote")
    );

    // Forgetting m1 (ordered by a running owner message) propagates over /api/lina/events and removes m1 from references.
    let (_, order_row, _) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "running",
        "user",
        "[LINA app 2026-12-21 09:10 UTC]\n\nForget that earlier quote",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Forget that earlier quote"}]}}),
    )
    .await;
    let outcome: String = store
        .scoped(&alpha, async |tx| {
            let row = tx
                .query_one(
                    "SELECT outcome FROM talk.forget_message($1, $2, 'owner')",
                    &[&m1_uid, &order_row],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap();
    assert_eq!(outcome, "forgotten");
    wait_talk_event(&mut socket, "alpha").await;

    let after_forget: Value = client()
        .get(format!("{}/alpha/talk?limit=2", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let refs_after = after_forget["references"].as_object().unwrap();
    assert!(
        !refs_after.contains_key(&m1_uid),
        "forgotten row must leave references"
    );
    assert!(
        refs_after.contains_key(&card_uid),
        "live item card remains in references"
    );
}

#[tokio::test]
async fn saving_replacement_image_versions_history_and_revalidates_picture_cache() {
    let (_db, store, _magpie, core) = setup("talk_queued_edit_image_cache").await;
    let conv = seed_app_conversation(&store, "alpha").await;
    let (_, _, msg_uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:00 UTC]\n\nFirst image",
        json!({
            "input": {"client": "web", "parts": [{"type": "text", "text": "First image"}, {"type": "image"}]},
            "parts": [{"type": "text", "text": "First image"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,Zmlyc3Q="}}]
        }),
    )
    .await;

    // Queued unedited picture must revalidate rather than cache for an hour.
    let img_url = format!("{}/alpha/talk/messages/{msg_uid}/images/0", core.agents);
    let first = client()
        .get(&img_url)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    assert_eq!(first.headers()["cache-control"], "private, no-cache");
    let first_etag = first.headers()["etag"].clone();
    assert_eq!(first.bytes().await.unwrap().as_ref(), b"first");

    // Hold and save a replacement image at position 0.
    let hold: Value = post_edit(&core, "alpha", &msg_uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let edit_id = hold["edit_id"].as_str().unwrap();
    let save = post_edit(
        &core,
        "alpha",
        &msg_uid,
        "save",
        json!({
            "edit_id": edit_id,
            "parts": [
                {"type": "text", "text": "Second image"},
                {"type": "image", "url": "data:image/png;base64,c2Vjb25k"}
            ]
        }),
    )
    .await;
    assert_eq!(save.status(), 200);

    // History exposes edit_version = 1.
    let hist: Value = client()
        .get(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    history_validator().validate(&hist).unwrap();
    let entry = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == msg_uid)
        .unwrap();
    assert_eq!(entry["edit_version"], 1);

    // Unversioned fetch revalidates with the replacement bytes and a new ETag.
    let unversioned = client()
        .get(&img_url)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(unversioned.status(), 200);
    assert_eq!(unversioned.headers()["cache-control"], "private, no-cache");
    assert_ne!(unversioned.headers()["etag"], first_etag);
    assert_eq!(unversioned.bytes().await.unwrap().as_ref(), b"second");

    // Exact versioned fetch is immutably cacheable.
    let versioned = client()
        .get(format!("{img_url}?v=1"))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(versioned.status(), 200);
    assert_eq!(
        versioned.headers()["cache-control"],
        "private, max-age=3600"
    );
    assert_eq!(versioned.bytes().await.unwrap().as_ref(), b"second");
}

#[tokio::test]
async fn admission_effects_block_edit_and_goal_edits_reject_view_references() {
    let (_db, store, _magpie, core) = setup("talk_queued_edit_guards").await;
    let alpha = AgentId::new("alpha");
    let app_conv = seed_app_conversation(&store, "alpha").await;

    // A queued numbered reply already mutated to-dos at admission and must reject hold.
    let (numbered_turn, _, numbered_uid) = seed_turn_message(
        &store,
        "alpha",
        app_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:00 UTC]\n\n3 done",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "3 done"}]}}),
    )
    .await;
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'gateway', 'agent', 'list applied', 'sha', now(), '{\"note\":{\"numbered\":true}}'::jsonb)",
                &[&format!("agent:alpha:{}", Uuid::new_v4().simple()), &app_conv.to_string(), &numbered_turn],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let r = post_edit(&core, "alpha", &numbered_uid, "hold", json!({})).await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "message_not_editable"
    );

    // An admission-time clarification card answer is also excluded from editing.
    let (_, _, answered_uid) = seed_turn_message(
        &store,
        "alpha",
        app_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:01 UTC]\n\nyes",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "yes"}]}, "admission_effect": true}),
    )
    .await;
    let r = post_edit(&core, "alpha", &answered_uid, "hold", json!({})).await;
    assert_eq!(r.status(), 409);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "message_not_editable"
    );

    // Goal-conversation edits reject view references just like POST /goals/items/{id}/talk.
    let goal_conv = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal_conv],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let (_, _, goal_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:02 UTC]\n\nCheck this",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Check this"}]}}),
    )
    .await;
    let hold: Value = post_edit(&core, "alpha", &goal_uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let edit_id = hold["edit_id"].as_str().unwrap();
    let refused = post_edit(
        &core,
        "alpha",
        &goal_uid,
        "save",
        json!({
            "edit_id": edit_id,
            "parts": [{"type": "reference", "kind": "view", "target": "view_0123456789ab"}]
        }),
    )
    .await;
    assert_eq!(refused.status(), 400);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"]["code"],
        "view_in_item_talk"
    );

    // Replacing an ordinary queued message with a numbered list action is rejected while keeping the hold.
    let (_, _, plain_uid) = seed_turn_message(
        &store,
        "alpha",
        app_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:03 UTC]\n\nCheck this later",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Check this later"}]}}),
    )
    .await;
    let plain_hold: Value = post_edit(&core, "alpha", &plain_uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let plain_edit_id = plain_hold["edit_id"].as_str().unwrap();
    let refused_action = post_edit(
        &core,
        "alpha",
        &plain_uid,
        "save",
        json!({
            "edit_id": plain_edit_id,
            "parts": [{"type": "text", "text": "Morning: 3 done"}]
        }),
    )
    .await;
    assert_eq!(refused_action.status(), 409);
    assert_eq!(
        refused_action.json::<Value>().await.unwrap()["error"]["code"],
        "numbered_action_in_edit"
    );
    let saved_plain = post_edit(
        &core,
        "alpha",
        &plain_uid,
        "save",
        json!({
            "edit_id": plain_edit_id,
            "parts": [{"type": "text", "text": "Check this tomorrow"}]
        }),
    )
    .await;
    assert_eq!(saved_plain.status(), 200);
    assert_eq!(
        saved_plain.json::<Value>().await.unwrap()["text"],
        "Check this tomorrow"
    );
}

#[tokio::test]
async fn startup_recovery_cancels_stale_holds_and_marks_draft_carried() {
    let db = support::database("talk_queued_edit_startup_recovery");
    db.lina_core(&["agent", "set", "alpha", "--model", "picky"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let alpha = AgentId::new("alpha");
    let conv = seed_app_conversation(&store, "alpha").await;

    // Seed a queued turn with an active hold before starting lina-core (which runs recover_turns + recover_interrupted_holds).
    let (turn_id, _, msg_uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:10 UTC]\n\nHeld before restart",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Held before restart"}]}}),
    )
    .await;
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state)
                 VALUES ('pre-restart-hold', 'alpha', $1, $2, $3, 'held')",
                &[&conv, &turn_id, &msg_uid],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let magpie = magpie::Magpie::start(vec![]);
    let core = Core::start(&db, &magpie);

    // Hold row must be cancelled and owner draft marked carried so neither is stranded or resurrected.
    let (turn_state, edit_state, has_finished, carried): (String, String, bool, bool) = store
        .scoped(&alpha, async |tx| {
            let t = tx
                .query_one("SELECT state FROM talk.turns WHERE turn_id = $1", &[&turn_id])
                .await?;
            let e = tx
                .query_one(
                    "SELECT state, finished_at IS NOT NULL FROM talk.queued_edits WHERE edit_id = 'pre-restart-hold'",
                    &[],
                )
                .await?;
            let m = tx
                .query_one(
                    "SELECT coalesce(native ? 'carried', false) FROM talk.messages WHERE uid = $1",
                    &[&msg_uid],
                )
                .await?;
            Ok((t.get(0), e.get(0), e.get(1), m.get(0)))
        })
        .await
        .unwrap();
    assert_eq!(turn_state, "interrupted");
    assert_eq!(edit_state, "cancelled");
    assert!(has_finished);
    assert!(carried);

    let save_res = post_edit(
        &core,
        "alpha",
        &msg_uid,
        "save",
        json!({"edit_id": "pre-restart-hold", "parts": [{"type": "text", "text": "Too late"}]}),
    )
    .await;
    assert_eq!(save_res.status(), 409);
    assert_eq!(
        save_res.json::<Value>().await.unwrap()["error"]["code"],
        "edit_cancelled"
    );
    let cancel_res = post_edit(
        &core,
        "alpha",
        &msg_uid,
        "cancel",
        json!({"edit_id": "pre-restart-hold"}),
    )
    .await;
    assert_eq!(cancel_res.status(), 200);
    assert_eq!(cancel_res.json::<Value>().await.unwrap()["replayed"], true);
}

#[tokio::test]
async fn saving_goal_edit_refreshes_later_queued_goal_digests() {
    let (_db, store, _magpie, core) = setup("talk_queued_goal_digest_refresh").await;
    let alpha = AgentId::new("alpha");
    let goal_conv = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal_conv],
            )
            .await?;
            lina_core::goals::goal_open(
                tx,
                &alpha,
                goal_conv,
                "Trip plan",
                "Plan the trip",
                None,
                None,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let (_, _, first_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal goal draft",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original goal draft"}]}}),
    )
    .await;
    let (_, _, digest_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA goal 2026-12-21 11:01 UTC]\n\nGoal: Trip plan\nEarlier in this conversation:\n- person: Original goal draft\n\nWhy you are woken: The person sent a message.",
        json!({"note": {}, "digest": {}}),
    )
    .await;
    // Turn C sits after Turn B and must never leak into B's regenerated digest.
    let (_, _, _later_c_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:02 UTC]\n\nHeld C draft",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Held C draft"}]}}),
    )
    .await;

    let hold: Value = post_edit(&core, "alpha", &first_uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let edit_id = hold["edit_id"].as_str().unwrap();
    let saved = post_edit(
        &core,
        "alpha",
        &first_uid,
        "save",
        json!({
            "edit_id": edit_id,
            "parts": [{"type": "text", "text": "Replaced goal instruction"}]
        }),
    )
    .await;
    assert_eq!(saved.status(), 200);

    let refreshed: String = store
        .scoped(&alpha, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT content FROM talk.messages WHERE uid = $1",
                    &[&digest_uid],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert!(
        refreshed.contains("Replaced goal instruction"),
        "{refreshed}"
    );
    assert!(!refreshed.contains("Original goal draft"), "{refreshed}");
    assert!(!refreshed.contains("Held C draft"), "{refreshed}");
    assert!(
        refreshed.contains("Why you are woken: The person sent a message."),
        "{refreshed}"
    );
}

/// Only the forget holds its own lock alone. Its query is a wait, as in other loops of the core.
const FORGET: &str = "EXISTS (SELECT FROM pg_locks AS l, hashtextextended('talk.forget_quoted_results', 0) AS key
    WHERE l.pid = a.pid AND l.locktype = 'advisory' AND l.granted AND l.mode = 'ExclusiveLock' AND l.objsubid = 1
        AND (l.classid::bigint << 32 | l.objid::bigint) = key)";
/// Kept out by the forget, or already past the edit's row. Other loops of the core may wait for the events lock too.
const EDIT: &str =
    "query LIKE '%lock_shared%forget_quoted_results%' OR EXISTS (SELECT FROM pg_locks AS l
    WHERE l.pid = a.pid AND l.relation = 'talk.queued_edits'::regclass)";

/// Returns once a session that `session` selects waits for a lock.
async fn blocked(owner: &tokio_postgres::Client, session: &str) {
    let waiting = format!(
        "SELECT EXISTS (SELECT FROM pg_stat_activity AS a
         WHERE datname = current_database() AND wait_event_type = 'Lock' AND ({session}))"
    );
    timeout(Duration::from_secs(5), async {
        while !owner
            .query_one(&waiting, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the session never waited for a lock");
}

/// The second change of one digest in a transaction makes PostgreSQL lock the digest's turn, which the edit holds.
#[tokio::test]
async fn holding_goal_edit_while_a_forget_withdraws_two_quoted_summaries_settles_both() {
    let (db, store, _magpie, core) = setup("talk_queued_goal_hold_forget").await;
    let alpha = AgentId::new("alpha");
    let app = seed_app_conversation(&store, "alpha").await;
    let goal = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, goal, "Vendors", "Find five", None, None)
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    let connect = async || {
        let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    };
    let (owner, row) = (connect().await, connect().await);
    let (mut target, mut quoted) = (Vec::new(), String::new());
    let mut summaries: Vec<i64> = Vec::new();
    for words in ["The birch is at Mill Lane.", "The pine is at Dock Road."] {
        let (turn, _, uid) =
            seed_turn_message(&store, "alpha", goal, "complete", "user", words, json!({})).await;
        let summary: i64 = owner
            .query_one(
                "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
                 SELECT 'alpha', conversation_id, 0, seq, seq, $2 FROM talk.turns WHERE turn_id = $1
                 RETURNING summary_id",
                &[&turn, &words],
            )
            .await
            .unwrap()
            .get(0);
        target.push(TargetRef::Message(uid));
        quoted += &format!("- [sum:{summary}] {words}\n");
        summaries.push(summary);
    }
    let (turn, _, edited) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal A",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original A"}]}}),
    )
    .await;
    let digest: i64 = owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                 scope, content, content_sha256, ts, native)
             SELECT 'digest', source, agent_id, session_id, conversation_id, turn_id, role, 'gateway', scope, $2, 'sha',
                 now(), $3 FROM talk.messages WHERE turn_id = $1 RETURNING message_id",
            &[
                &turn,
                &format!("[LINA goal 2026-12-21 11:01 UTC]\n\nGoal: Vendors\n{quoted}\nWhy you are woken: The person sent a message."),
                &json!({"note": {}, "digest": {}, "digest_summaries": summaries}),
            ],
        )
        .await
        .unwrap()
        .get(0);
    let refs: Vec<String> = target.iter().map(TargetRef::display).collect();
    let words = format!("Forget {}.", refs.join(" and "));
    let (order, _, _) =
        seed_turn_message(&store, "alpha", app, "running", "user", &words, json!({})).await;

    // The forget has the events lock and waits to change the digest for the first time. The hold starts then.
    row.batch_execute(&format!(
        "BEGIN; SELECT FROM talk.messages WHERE message_id = {digest} FOR UPDATE"
    ))
    .await
    .unwrap();
    let forgetting = forget::run(&store, None, &alpha, order, &target, Scope::Item);
    let holding = async {
        blocked(&owner, FORGET).await;
        post_edit(&core, "alpha", &edited, "hold", json!({})).await
    };
    let release = async {
        blocked(&owner, EDIT).await;
        row.batch_execute("COMMIT").await.unwrap();
    };
    let (forgotten, held, ()) = tokio::join!(forgetting, holding, release);
    assert_eq!(forgotten.unwrap().forgotten, refs);
    assert_eq!(held.status(), 200, "{}", held.text().await.unwrap());
    let stored: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE message_id = $1",
            &[&digest],
        )
        .await
        .unwrap()
        .get(0);
    assert!(stored.contains("Why you are woken"), "{stored}");
    for place in ["Mill Lane", "Dock Road"] {
        assert!(!stored.contains(place), "{stored}");
    }
}

#[tokio::test]
async fn holding_goal_edit_while_a_wake_is_queued_settles_both() {
    let (db, store, _magpie, core) = setup("talk_queued_goal_hold_wake").await;
    let alpha = AgentId::new("alpha");
    let goal = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, goal, "Vendors", "Find five", None, None)
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    let connect = async || {
        let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    };
    let (owner, row) = (connect().await, connect().await);
    let (_, _, edited) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal A",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original A"}]}}),
    )
    .await;

    // This lock stops the wake at the conversation, where it has the events lock, and lets the new edit row pass.
    row.batch_execute(&format!(
        "BEGIN; SELECT FROM talk.conversations WHERE conversation_id = '{goal}' FOR KEY SHARE"
    ))
    .await
    .unwrap();
    let pid: i32 = row
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let waking = store.scoped(&alpha, async |tx| {
        lina_core::goals::test_admit_wake(tx, &alpha, goal).await
    });
    let holding = async {
        blocked(&owner, &format!("{pid} = ANY(pg_blocking_pids(a.pid))")).await;
        post_edit(&core, "alpha", &edited, "hold", json!({})).await
    };
    let release = async {
        blocked(&owner, EDIT).await;
        row.batch_execute("COMMIT").await.unwrap();
    };
    let (woken, held, ()) = tokio::join!(waking, holding, release);
    assert!(woken.unwrap().contains("Vendors"));
    assert_eq!(held.status(), 200, "{}", held.text().await.unwrap());
}

/// The edit locks the message and then waits for the events lock. The wake holds that lock and would tell the message.
#[tokio::test]
async fn holding_an_app_message_while_a_wake_tells_it_settles_both_and_the_next_wake_tells_it() {
    let (db, store, _magpie, core) = setup("talk_queued_hold_told").await;
    let alpha = AgentId::new("alpha");
    let app = seed_app_conversation(&store, "alpha").await;
    let session = Uuid::new_v4();
    let goal = store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&session],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, session, "Vendors", "Find five", None, None)
                .await
        })
        .await
        .unwrap();
    let words = "Skip the vendor in Busan";
    let (_, _, edited) = seed_turn_message(
        &store,
        "alpha",
        app,
        "queued",
        "user",
        &format!("[LINA app 2026-12-21 11:00 UTC]\n\n{words}"),
        json!({"ref": {"kind": "goal", "id": goal.0}, "input": {"client": "web", "parts": [{"type": "text", "text": words}]}}),
    )
    .await;
    let connect = async || {
        let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    };
    let (owner, row) = (connect().await, connect().await);
    // Stops the wake at the goal's conversation, where it has the events lock and has yet to reach the message.
    row.batch_execute(&format!(
        "BEGIN; SELECT FROM talk.conversations WHERE conversation_id = '{session}' FOR KEY SHARE"
    ))
    .await
    .unwrap();
    let pid: i32 = row
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let wake = || {
        store.scoped(&alpha, async |tx| {
            lina_core::goals::test_admit_wake(tx, &alpha, session).await
        })
    };
    let holding = async {
        blocked(&owner, &format!("{pid} = ANY(pg_blocking_pids(a.pid))")).await;
        post_edit(&core, "alpha", &edited, "hold", json!({"edit_id": "told"})).await
    };
    let release = async {
        blocked(&owner, EDIT).await;
        row.batch_execute("COMMIT").await.unwrap();
    };
    let (woken, held, ()) = tokio::join!(wake(), holding, release);
    let woken = woken.unwrap();
    assert_eq!(held.status(), 200, "{}", held.text().await.unwrap());
    assert!(!woken.contains(words), "{woken}");
    let cancelled = post_edit(
        &core,
        "alpha",
        &edited,
        "cancel",
        json!({"edit_id": "told"}),
    )
    .await;
    assert_eq!(cancelled.status(), 200);
    let next = wake().await.unwrap();
    assert!(next.contains(words), "{next}");
}

#[tokio::test]
async fn saving_goal_edit_while_a_forget_withdraws_a_quoted_summary_settles_both() {
    let (db, store, _magpie, core) = setup("talk_queued_goal_forget").await;
    let alpha = AgentId::new("alpha");
    let app = seed_app_conversation(&store, "alpha").await;
    let goal = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, goal, "Vendors", "Find five", None, None)
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    let connect = async || {
        let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    };
    // A transaction sees one frozen pg_stat_activity, so the lock is held on a second connection.
    let (owner, events) = (connect().await, connect().await);
    let line: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, at, grade, text, who)
             VALUES ('*', current_date, 'owner', 'Lives at a private address.', 'person:owner') RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    // An older turn searched the line, a summary retells the turn, and a queued digest quotes the summary and a message.
    let code = "The door code is 4711.";
    let words = format!("[LINA app 2026-12-21 10:59 UTC]\n\n{code}");
    let (_, coded, coded_uid) =
        seed_turn_message(&store, "alpha", goal, "complete", "user", &words, json!({})).await;
    let hits = json!({"hits": [{"ref": format!("line:{line}"), "kind": "line", "excerpt": "Lives at a private address."}]});
    let (searching, searched, _) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "complete",
        "tool",
        &hits.to_string(),
        json!({}),
    )
    .await;
    owner
        .execute(
            "UPDATE talk.messages SET tool_name = 'search', tool_call_id = 'call-1' WHERE message_id = $1",
            &[&searched],
        )
        .await
        .unwrap();
    let summary: i64 = owner
        .query_one(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
             SELECT 'alpha', conversation_id, 0, seq, seq, 'Named a private address.'
             FROM talk.turns WHERE turn_id = $1 RETURNING summary_id",
            &[&searching],
        )
        .await
        .unwrap()
        .get(0);
    let (_, _, edited) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal A",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original A"}]}}),
    )
    .await;
    let why = "\n\nWhy you are woken: The person sent a message.";
    let (_, digest, _) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "queued",
        "user",
        &format!("[LINA goal 2026-12-21 11:01 UTC]\n\nGoal: Vendors\n- [sum:{summary}] Named a private address.\nEarlier in this conversation:\n- person: {code}{why}"),
        json!({"note": {}, "digest": {}, "digest_summaries": [summary],
            "quoted": [{"message": coded, "from": code.len() + why.len(), "to": why.len()}]}),
    )
    .await;
    let (order, _, _) = seed_turn_message(
        &store,
        "alpha",
        app,
        "running",
        "user",
        &format!("Forget line:{line} and msg:{coded_uid}."),
        json!({}),
    )
    .await;
    let held: Value = post_edit(&core, "alpha", &edited, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();

    // The forget is first in line for the events lock, which it needs before it reaches the digest. The save starts then.
    events
        .batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    let target = [TargetRef::Line(line), TargetRef::Message(coded_uid)];
    let forgetting = forget::run(&store, None, &alpha, order, &target, Scope::Item);
    let saving = async {
        blocked(&owner, FORGET).await;
        let body =
            json!({"edit_id": held["edit_id"], "parts": [{"type": "text", "text": "Updated A"}]});
        post_edit(&core, "alpha", &edited, "save", body).await
    };
    let release = async {
        blocked(&owner, EDIT).await;
        events.batch_execute("COMMIT").await.unwrap();
    };
    let (forgotten, saved, ()) = tokio::join!(forgetting, saving, release);
    assert_eq!(
        forgotten.unwrap().forgotten,
        target.map(|target| target.display())
    );
    assert_eq!(saved.status(), 200, "{}", saved.text().await.unwrap());
    let stored: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE message_id = $1",
            &[&digest],
        )
        .await
        .unwrap()
        .get(0);
    assert!(stored.contains("Updated A"), "{stored}");
    assert!(!stored.contains("private address"), "{stored}");
    assert!(!stored.contains(code), "{stored}");
}

/// An agent can read a digest that still waits. A saved edit then renders it again, with other summaries.
#[tokio::test]
async fn a_copy_of_an_earlier_render_of_a_digest_loses_the_words_of_a_summary_the_edit_dropped() {
    let (db, store, _magpie, core) = setup("talk_queued_goal_dropped").await;
    let alpha = AgentId::new("alpha");
    let app = seed_app_conversation(&store, "alpha").await;
    let goal = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal],
            )
            .await?;
            lina_core::goals::goal_open(tx, &alpha, goal, "Vendors", "Find five", None, None)
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let line: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, at, grade, text, who)
             VALUES ('*', current_date, 'owner', 'Lives at a private address.', 'person:owner') RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let hits = json!({"hits": [{"ref": format!("line:{line}"), "kind": "line", "excerpt": "Lives at a private address."}]});
    // One summary retells a turn that searched the line, the other a turn that did not.
    let mut summaries = Vec::new();
    for (role, content, text) in [
        ("tool", hits.to_string(), "Named a private address."),
        ("user", "Which wood?".to_owned(), "Compared birch and pine."),
    ] {
        let (turn, message, _) =
            seed_turn_message(&store, "alpha", goal, "complete", role, &content, json!({})).await;
        if role == "tool" {
            owner
                .execute(
                    "UPDATE talk.messages SET tool_name = 'search', tool_call_id = 'call-1' WHERE message_id = $1",
                    &[&message],
                )
                .await
                .unwrap();
        }
        let id: i64 = owner
            .query_one(
                "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
                 SELECT 'alpha', conversation_id, 0, seq, seq, $2 FROM talk.turns WHERE turn_id = $1
                 RETURNING summary_id",
                &[&turn, &text],
            )
            .await
            .unwrap()
            .get(0);
        summaries.push((id, text));
    }
    let digest = async |state: &str, (id, text): (i64, &str)| {
        let content = format!(
            "[LINA goal 2026-12-21 11:01 UTC]\n\nGoal: Vendors\n- [sum:{id}] {text}\n\nWhy you are woken: The person sent a message."
        );
        let native = json!({"note": {}, "digest": {}, "digest_summaries": [id]});
        seed_turn_message(&store, "alpha", goal, state, "user", &content, native)
            .await
            .2
    };
    let kept = digest("complete", summaries[1]).await;
    let (_, _, edited) = seed_turn_message(
        &store,
        "alpha",
        goal,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal A",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original A"}]}}),
    )
    .await;
    let waiting = digest("queued", summaries[0]).await;

    let words = format!("Forget line:{line}.");
    let (order, _, said) =
        seed_turn_message(&store, "alpha", app, "running", "user", &words, json!({})).await;
    let turn = Turn::test_new(alpha.clone(), app, order, said, words, false);
    let services = TestServices::new(
        store.clone(),
        env!("CARGO_TARGET_TMPDIR").into(),
        std::sync::Arc::new(presend::Disabled),
    );
    let read = async |uid: &str, tool: &str, arguments: Value| {
        let answer = Tools::test_run(&services, &turn, tool, &arguments).await;
        owner
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                     scope, content, content_sha256, ts, tool_call_id, tool_name)
                 VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'gateway', 'agent', $4, 'sha', now(), $1, $5)",
                &[&uid, &app.to_string(), &order, &answer.to_string(), &tool],
            )
            .await
            .unwrap();
    };
    let stored = async |uid: &str| -> String {
        owner
            .query_one("SELECT content FROM talk.messages WHERE uid = $1", &[&uid])
            .await
            .unwrap()
            .get(0)
    };
    read("opened", "open", json!({"ref": format!("msg:{waiting}")})).await;
    read("found", "search", json!({"query": "private address"})).await;
    read("other", "open", json!({"ref": format!("msg:{kept}")})).await;
    assert!(
        stored("found")
            .await
            .contains(&format!("\"msg:{waiting}\""))
    );

    let held: Value = post_edit(&core, "alpha", &edited, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let body =
        json!({"edit_id": held["edit_id"], "parts": [{"type": "text", "text": "Updated A"}]});
    let saved = post_edit(&core, "alpha", &edited, "save", body).await;
    assert_eq!(saved.status(), 200, "{}", saved.text().await.unwrap());
    let rendered = stored(&waiting).await;
    assert!(rendered.contains("Updated A"), "{rendered}");
    assert!(!rendered.contains("private address"), "{rendered}");
    read("fresh", "open", json!({"ref": format!("msg:{waiting}")})).await;
    let (other, fresh) = (stored("other").await, stored("fresh").await);
    assert!(other.contains("Compared birch and pine."), "{other}");
    for uid in ["opened", "found"] {
        let text = stored(uid).await;
        assert!(text.contains("Named a private address."), "{uid}: {text}");
    }

    let target = [TargetRef::Line(line)];
    let forgotten = forget::run(&store, None, &alpha, order, &target, Scope::Item).await;
    assert_eq!(forgotten.unwrap().forgotten, [format!("line:{line}")]);
    for (uid, name) in [("opened", "a copy by open"), ("found", "a copy by search")] {
        let text = stored(uid).await;
        assert!(
            !text.contains("private address"),
            "{name} of the earlier render keeps it: {text}"
        );
    }
    assert_eq!(stored("other").await, other, "a copy of another digest");
    assert_eq!(stored("fresh").await, fresh, "a copy of the new render");
}

#[tokio::test]
async fn saving_goal_edit_and_holding_later_turn_share_lock_order() {
    let (_db, store, _magpie, core) = setup("talk_queued_goal_lock_order").await;
    let alpha = AgentId::new("alpha");
    let goal_conv = Uuid::new_v4();
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'sys')",
                &[&goal_conv],
            )
            .await?;
            lina_core::goals::goal_open(
                tx,
                &alpha,
                goal_conv,
                "Lock order",
                "Check save vs hold",
                None,
                None,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let (_, _, first_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nOriginal A",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Original A"}]}}),
    )
    .await;
    let (second_turn, _, digest_uid) = seed_turn_message(
        &store,
        "alpha",
        goal_conv,
        "queued",
        "user",
        "[LINA goal 2026-12-21 11:01 UTC]\n\nGoal: Lock order\nEarlier in this conversation:\n- person: Original A\n\nWhy you are woken: The person sent a message.",
        json!({"note": {}, "digest": {}}),
    )
    .await;

    let hold_a: Value = post_edit(&core, "alpha", &first_uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let edit_a = hold_a["edit_id"].as_str().unwrap().to_owned();

    // Simulate hold(B) after LOCK_MESSAGE_TURN and before events::append():
    // hold B's turn row lock while save(A) starts and waits for B's turn row lock.
    let (b_locked_tx, b_locked_rx) = tokio::sync::oneshot::channel();
    let (acquire_events_tx, acquire_events_rx) = tokio::sync::oneshot::channel();
    let hold_store = store.clone();
    let hold_agent = alpha.clone();
    let hold_task = tokio::spawn(async move {
        hold_store
            .scoped(&hold_agent, async |tx| {
                tx.query_one(
                    "SELECT 1 FROM talk.turns WHERE turn_id = $1 FOR UPDATE",
                    &[&second_turn],
                )
                .await?;
                let _ = b_locked_tx.send(());
                acquire_events_rx.await.unwrap();
                tx.execute(
                    "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))",
                    &[],
                )
                .await?;
                Ok(())
            })
            .await
    });
    b_locked_rx.await.unwrap();

    let agents_url = core.agents.clone();
    let first_uid_for_save = first_uid.clone();
    let save_task = tokio::spawn(async move {
        client()
            .post(format!(
                "{agents_url}/alpha/talk/messages/{first_uid_for_save}/edit/save"
            ))
            .header("x-lina-token", TOKEN)
            .json(&json!({
                "edit_id": edit_a,
                "parts": [{"type": "text", "text": "Updated A"}]
            }))
            .send()
            .await
            .unwrap()
    });

    // Wait until save(A) is blocked waiting on B's turn-row lock (or events::LOCK).
    timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = store
                .scoped(&alpha, async |tx| {
                    Ok(tx
                        .query_one(
                            "SELECT EXISTS (
                                SELECT 1 FROM pg_stat_activity
                                WHERE wait_event_type = 'Lock'
                                  AND state = 'active'
                                  AND query LIKE '%FOR UPDATE OF t%'
                                  AND query LIKE '%talk.turns%'
                            )",
                            &[],
                        )
                        .await?
                        .get(0))
                })
                .await
                .unwrap();
            if waiting {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("save(A) did not wait on B's turn lock");

    // If save(A) acquired events::LOCK before locking B's turn row, this deadlocks.
    let _ = acquire_events_tx.send(());
    let hold_res = timeout(Duration::from_secs(5), hold_task)
        .await
        .expect("hold(B) timed out")
        .unwrap();
    let save_res = timeout(Duration::from_secs(5), save_task)
        .await
        .expect("save(A) timed out")
        .unwrap();

    hold_res.expect("hold(B) must acquire events lock without deadlocking save(A)");
    assert_eq!(
        save_res.status(),
        200,
        "save(A) must succeed without deadlock: {}",
        save_res.text().await.unwrap()
    );

    let refreshed: String = store
        .scoped(&alpha, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT content FROM talk.messages WHERE uid = $1",
                    &[&digest_uid],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert!(refreshed.contains("Updated A"), "{refreshed}");
    assert!(!refreshed.contains("Original A"), "{refreshed}");
}

/// Lets a hold of `queued` and `rival` queue for the events' lock, in the order `rival_first` names, before either gets
/// it. `pid` is the session `rival` runs on.
async fn hold_beside<T: Send + 'static>(
    db: &Database,
    core: &Core,
    queued: &str,
    (pid, rival): (i32, impl Future<Output = T> + Send + 'static),
    rival_first: bool,
) -> (reqwest::Response, T) {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let blocked = async |what: &str, waiting: &str| {
        let sql =
            format!("SELECT EXISTS (SELECT FROM pg_locks AS w WHERE NOT w.granted AND {waiting})");
        timeout(Duration::from_secs(20), async {
            while !owner.query_one(&sql, &[]).await.unwrap().get::<_, bool>(0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what} never waited, rival first: {rival_first}"));
    };
    let rival_waits = format!("w.pid = {pid}");
    // Only a hold locks a row of talk.queued_edits. pg_stat_activity would stand still in the transaction that asks.
    let hold_waits = "EXISTS (SELECT FROM pg_locks AS l WHERE l.pid = w.pid AND l.granted
        AND l.mode = 'RowShareLock' AND l.relation = 'talk.queued_edits'::regclass
        AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    let hold = post_edit(core, "alpha", queued, "hold", json!({}));
    tokio::pin!(hold);

    owner
        .batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    let mut rival = Some(rival);
    let mut running = None;
    if rival_first {
        running = rival.take().map(tokio::spawn);
        blocked("the rival", &rival_waits).await;
    }
    tokio::select! {
        early = &mut hold => panic!("the hold did not wait: {:?}", early.text().await),
        () = blocked("the hold", hold_waits) => {}
    }
    if let Some(rival) = rival {
        running = Some(tokio::spawn(rival));
        blocked("the rival", &rival_waits).await;
    }
    owner.batch_execute("COMMIT").await.unwrap();
    (hold.await, running.unwrap().await.unwrap())
}

/// A store with one connection, and the session it runs on.
async fn one_session(db: &Database) -> (Store, i32) {
    let one = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let pid = one
        .shared(async |tx| Ok(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0)))
        .await
        .unwrap();
    (one, pid)
}

#[tokio::test]
async fn holding_and_forgetting_the_same_queued_message_share_lock_order() {
    for (name, forget_first) in [("edit_forget_first", true), ("edit_hold_first", false)] {
        let (db, store, _magpie, core) = setup(name).await;
        let conv = seed_app_conversation(&store, "alpha").await;
        let seed = async |state, text: String| {
            seed_turn_message(&store, "alpha", conv, state, "user", &text, json!({})).await
        };
        let (_, _, queued) = seed("queued", "I like green tea.".into()).await;
        let (asking, _, _) = seed("running", format!("Forget msg:{queued}")).await;

        let (one, pid) = one_session(&db).await;
        let refs = [TargetRef::Message(queued.clone())];
        let forget = async move {
            forget::run(
                &one,
                None,
                &AgentId::new("alpha"),
                asking,
                &refs,
                Scope::Item,
            )
            .await
        };
        let (held, forgotten) = hold_beside(&db, &core, &queued, (pid, forget), forget_first).await;

        assert_eq!(
            forgotten
                .unwrap_or_else(|error| panic!("{name}: {error:?}"))
                .forgotten,
            [format!("msg:{queued}")],
            "{name}"
        );
        // A message that is already forgotten is no longer queued; that is the hold's own answer, not a failure.
        let status = held.status();
        let body = held.text().await.unwrap();
        assert_eq!(
            status,
            if forget_first { 409 } else { 200 },
            "{name}: {body}"
        );
    }
}

#[tokio::test]
async fn holding_a_queued_message_and_a_new_message_to_its_chat_both_go_through() {
    const TEXT: &str = "Please also look at the lemon tree.";
    for (name, message_first) in [("edit_message_first", true), ("edit_message_second", false)] {
        let (db, store, _magpie, core) = setup(name).await;
        let conv = seed_app_conversation(&store, "alpha").await;
        let (_, _, queued) = seed_turn_message(
            &store,
            "alpha",
            conv,
            "queued",
            "user",
            "I like green tea.",
            json!({}),
        )
        .await;

        let (one, pid) = one_session(&db).await;
        let request = IntakeRequest {
            request_key: Uuid::new_v4().to_string(),
            agent: "alpha".into(),
            source: Source::Owner,
            sender: "owner".into(),
            text: TEXT.into(),
            outside: None,
            reply_to: None,
            thread_key: None,
            is_bot: false,
            kind: None,
            size: None,
        };
        let message = async move {
            intake::receive(&one, &request, &IntakeConfig::default())
                .await
                .map(drop)
                .map_err(|error| format!("{error:?}"))
        };
        let (held, received) =
            hold_beside(&db, &core, &queued, (pid, message), message_first).await;

        let status = held.status();
        let body = held.text().await.unwrap();
        assert_eq!((status.as_u16(), received), (200, Ok(())), "{name}: {body}");
        let stored: i64 = store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let sql = "SELECT count(*) FROM talk.turns JOIN talk.messages USING (turn_id)
                    WHERE talk.turns.conversation_id = $1 AND state = 'queued' AND strpos(content, $2) > 0";
                Ok(tx.query_one(sql, &[&conv, &TEXT]).await?.get(0))
            })
            .await
            .unwrap();
        assert_eq!(stored, 1, "{name}");
    }
}

/// Waits until `n` backends of this database wait for a lock.
async fn waiting(db: &tokio_postgres::Client, n: i64) {
    timeout(Duration::from_secs(10), async {
        loop {
            db.execute("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            let waits: i64 = db
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND cardinality(pg_blocking_pids(pid)) > 0",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waits >= n {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the backends must wait for a lock");
}

#[tokio::test]
async fn removing_pasted_text_never_deadlocks_with_a_correction_and_captures_its_claims() {
    let (db, store, _magpie, core) = setup("talk_queued_edit_pasted").await;
    let conv = seed_app_conversation(&store, "alpha").await;
    let (turn, _, uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 10:00 UTC]\n\nSee below",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "See below"}]}}),
    )
    .await;
    let connect = async || {
        let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
    };
    let (owner, writer) = (connect().await, connect().await);
    owner
        .batch_execute(&format!(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                 scope, content, content_sha256, ts, native)
             VALUES ('pasted', 'agent', 'alpha', '{conv}', '{conv}', '{turn}', 'user', 'outside',
                 'agent', 'Dates', 'sha', now(), '{{\"pasted\": [{{\"text\": \"Dates\"}}]}}');
             INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
                 VALUES ('album', '*', 'project', 'Album', '');
             INSERT INTO memory.lines (agent_id, at, grade, text, who)
                 SELECT '*', '2026-12-01', 'owner', 'Delivery ' || n, 'person:owner' FROM generate_series(1, 2) n;
             INSERT INTO memory.line_sources (line_id, message_id, agent_id)
                 SELECT line_id, message_id, '*' FROM memory.lines, talk.messages WHERE uid = 'pasted' ORDER BY line_id"
        ))
        .await
        .unwrap();
    let mut held: Vec<(Uuid, i64)> = Vec::new();
    for (n, name) in ["Original", "Remix"].into_iter().enumerate() {
        let row = owner
            .query_one(
                "SELECT memory.milestone_for((SELECT page_id FROM memory.pages WHERE slug = 'album'), $1, 'demo', 1, true),
                     (SELECT line_id FROM memory.lines ORDER BY line_id OFFSET $2 LIMIT 1)",
                &[&name, &(n as i64)],
            )
            .await
            .unwrap();
        held.push((row.get(0), row.get(1)));
    }
    let correct = "SELECT seq FROM memory.correct_milestone($1, NULL, '2026-12-23', NULL, $2, 'original', $3)";
    owner
        .query_one(correct, &[&held[0].0, &held[0].1, &"start"])
        .await
        .unwrap();
    let work = Uuid::new_v4();
    owner
        .execute(
            "SELECT memory.depend('task', $1, 'milestone', $2, NULL)",
            &[&work, &held[0].0],
        )
        .await
        .unwrap();

    let hold: Value = post_edit(&core, "alpha", &uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    // The save reaches the first line's claim, and the correction the second line, before either gets the scope.
    owner
        .batch_execute("BEGIN; SELECT FROM memory.graph_scopes FOR UPDATE")
        .await
        .unwrap();
    let body =
        json!({"edit_id": hold["edit_id"], "parts": [{"type": "text", "text": "Never mind"}]});
    let (saved, corrected, ()) = tokio::join!(
        post_edit(&core, "alpha", &uid, "save", body),
        async {
            waiting(&owner, 1).await;
            writer
                .query_one(correct, &[&held[1].0, &held[1].1, &"moved"])
                .await
        },
        async {
            waiting(&owner, 2).await;
            owner.batch_execute("COMMIT").await.unwrap();
        }
    );
    assert_eq!(saved.status(), 200);
    assert_eq!(
        corrected.unwrap_err().code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
    let left: (i64, i64, i64) = owner
        .query_one(
            "SELECT (SELECT count(*) FROM talk.messages WHERE uid = 'pasted'), (SELECT count(*) FROM memory.claims),
                 (SELECT count(*) FROM memory.impact_captures WHERE consumer_id = $1 AND settled_at IS NULL)",
            &[&work],
        )
        .await
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .unwrap();
    assert_eq!(left, (0, 0, 1));
}

/// Without that wait, changing or removing the part can deadlock with a forget or with `remember`.
#[tokio::test]
async fn only_an_edit_of_a_message_with_pasted_text_waits_for_a_forget() {
    let (db, store, _magpie, core) = setup("talk_queued_edit_waits").await;
    let conv = seed_app_conversation(&store, "alpha").await;
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let text = json!({"type": "text", "text": "Never mind"});
    let pasted = json!({"type": "pasted", "text": "New dates"});
    for (name, had_part, parts) in [
        ("plain", false, json!([text])),
        ("removed", true, json!([text])),
        ("replaced", true, json!([text, pasted])),
    ] {
        let (turn, _, uid) = seed_turn_message(
            &store,
            "alpha",
            conv,
            "queued",
            "user",
            "[LINA app 2026-12-21 10:00 UTC]\n\nSee below",
            json!({"input": {"client": "web", "parts": [{"type": "text", "text": "See below"}]}}),
        )
        .await;
        if had_part {
            owner
                .execute(
                    "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role,
                         speaker, scope, content, content_sha256, ts, native)
                     VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'outside', 'agent', 'Dates', 'sha', now(),
                         '{\"pasted\": [{\"text\": \"Dates\"}]}')",
                    &[&name, &conv.to_string(), &turn],
                )
                .await
                .unwrap();
        }
        let hold: Value = post_edit(&core, "alpha", &uid, "hold", json!({}))
            .await
            .json()
            .await
            .unwrap();
        let body = json!({"edit_id": hold["edit_id"], "parts": parts});
        // What a running forget holds.
        owner
            .batch_execute(
                "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))",
            )
            .await
            .unwrap();
        let save = post_edit(&core, "alpha", &uid, "save", body);
        let saved = if had_part {
            let (saved, ()) = tokio::join!(save, async {
                waiting(&owner, 1).await;
                owner.batch_execute("COMMIT").await.unwrap();
            });
            saved
        } else {
            let saved = timeout(Duration::from_secs(10), save).await.expect(name);
            owner.batch_execute("COMMIT").await.unwrap();
            saved
        };
        assert_eq!(saved.status(), 200, "{name}");
    }
}

/// Saving an edit can delete the pasted block of its message, and what goes takes the bond lock. A forget and a
/// save can take that lock and the lock of events in opposite orders, so a save waits for a forget before it locks anything.
#[tokio::test]
async fn saving_an_edit_without_its_pasted_block_waits_for_a_forget() {
    let (db, store, _magpie, core) = setup("talk_queued_edit_forget_order").await;
    let conv = seed_app_conversation(&store, "alpha").await;
    let (_, _, uid) = seed_turn_message(
        &store,
        "alpha",
        conv,
        "queued",
        "user",
        "[LINA app 2026-12-21 11:00 UTC]\n\nRead this.",
        json!({"input": {"client": "web", "parts": [{"type": "text", "text": "Read this."}]}}),
    )
    .await;
    let (forget, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    forget
        .batch_execute(&format!(
            "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
                 SELECT uid || ':outside', source, agent_id, holder, session_id, conversation_id, turn_id, role, 'outside', scope, 'A pasted block.', 'sha', now(),
                     '{{\"pasted\": [\"A pasted block.\"]}}'
                 FROM talk.messages WHERE uid = '{uid}';
             INSERT INTO memory.inner_notes (agent_id, holder, source_kind, source_timer_key, felt, plain_unsaid)
                 VALUES ('alpha', 'owner', 'timer', 'night', 'calm', 'Unsaid');"
        ))
        .await
        .unwrap();
    let hold: Value = post_edit(&core, "alpha", &uid, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let body =
        json!({"edit_id": hold["edit_id"], "parts": [{"type": "text", "text": "Never mind."}]});

    // Stands for a forget that is still running: it holds its own lock and the bond.
    forget
        .batch_execute(
            "BEGIN;
             SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
             SELECT pg_advisory_xact_lock(hashtextextended('alpha' || E'\\x1f' || 'owner', 179));",
        )
        .await
        .unwrap();
    let forgets = async {
        timeout(Duration::from_secs(5), async {
            let waits =
                "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
            while !forget
                .query_one(waits, &[])
                .await
                .unwrap()
                .get::<_, bool>(0)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the save did not wait for the forget");
        forget
            .batch_execute(
                "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0)); COMMIT",
            )
            .await
            .expect("a save and a forget deadlocked");
    };
    let (saved, ()) = tokio::join!(post_edit(&core, "alpha", &uid, "save", body), forgets);
    assert_eq!(saved.status(), 200, "a save and a forget deadlocked");
    let blocks: i64 = forget
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE speaker = 'outside'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(blocks, 0);
}
