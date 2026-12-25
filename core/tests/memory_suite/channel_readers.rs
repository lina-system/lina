use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use lina_core::channels::intake::{ChannelAttachment, ChannelMessage, ingest};
use lina_core::channels::passes;
use lina_core::channels::readers::{self, Endpoints, NODE, ReaderState};
use lina_core::permissions::secrets::{Account, Field, Op, Secret, Secrets as _, StandIn, Vault};
use lina_core::settings::{SettingsEdit, SettingsWrite, settings_revision, settings_write};
use lina_core::store::{OwnerStore, Store};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpSocket};
use tokio_postgres::{Client, Config};

use crate::{owner, shared, store, support};

async fn owner_store_for(db: &support::Database) -> OwnerStore {
    let cfg: Config = db.owner_dsn().parse().unwrap();
    OwnerStore::connect(cfg, 2).await.unwrap()
}

async fn apply_settings(s: &Store, patch: Value) -> SettingsWrite {
    shared(s, async |tx| {
        let rev = settings_revision(tx, None).await?.unwrap();
        let etag = rev.etag();
        settings_write(
            tx,
            &etag,
            SettingsEdit::Patch(&patch),
            &json!({"kind": "owner"}),
            false,
        )
        .await
    })
    .await
}

async fn vault_with(items: &[(&str, &str, &str)]) -> Vault {
    let stand_in = StandIn::default();
    for &(title, label, value) in items {
        stand_in
            .add(
                title,
                vec![Field {
                    label: label.to_owned(),
                    value: Secret::from(value.to_owned()),
                    concealed: true,
                }],
            )
            .await
            .unwrap();
    }
    Vault::StandIn {
        name: "tests".to_owned(),
        items: stand_in,
    }
}

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&Utc)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedCall {
    method: Method,
    path: String,
    query: Option<String>,
}

fn parse_query(uri: &Uri) -> HashMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect()
}

type MockHandler<S> = fn(State<S>, Method, Uri, HeaderMap, HashMap<String, String>) -> Response;

async fn start_mock<S>(state: S, handler: MockHandler<S>) -> String
where
    S: Clone + Send + Sync + 'static,
{
    let app = Router::new()
        .fallback(any(
            move |st: State<S>, m: Method, uri: Uri, headers: HeaderMap| async move {
                let query = parse_query(&uri);
                handler(st, m, uri, headers, query)
            },
        ))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn discord_mail_and_slack_intake_is_idempotent_and_updates_changed_rows() {
    let db = support::database("channel_readers_intake");
    let mut c = owner(&db).await;

    let initial = vec![
        ChannelMessage {
            channel: "discord".to_owned(),
            account: "u-rin".to_owned(),
            room: "ch-10".to_owned(),
            room_name: Some("Guild / #general".to_owned()),
            id: "1001".to_owned(),
            sender: "u-mira".to_owned(),
            sender_name: Some("Mira".to_owned()),
            sender_phone: None,
            sender_mail: None,
            ts: "2026-12-01T10:00:00+00:00".to_owned(),
            text: "Meeting starts at ten.".to_owned(),
            attachments: vec![ChannelAttachment {
                name: "notes.txt".to_owned(),
                kind: "text/plain".to_owned(),
            }],
        },
        ChannelMessage {
            channel: "mail".to_owned(),
            account: "rin@example.test".to_owned(),
            room: "thr-1".to_owned(),
            room_name: Some("Quarterly plan".to_owned()),
            id: "mail-1".to_owned(),
            sender: "tavi@example.test".to_owned(),
            sender_name: Some("Tavi".to_owned()),
            sender_phone: None,
            sender_mail: Some("tavi@example.test".to_owned()),
            ts: "2026-12-01T11:00:00+00:00".to_owned(),
            text: "Attached is the draft.".to_owned(),
            attachments: vec![ChannelAttachment {
                name: "draft.pdf".to_owned(),
                kind: "application/pdf".to_owned(),
            }],
        },
        ChannelMessage {
            channel: "slack".to_owned(),
            account: "U-RIN".to_owned(),
            room: "C-OPS".to_owned(),
            room_name: Some("ops".to_owned()),
            id: "1764586800.000100".to_owned(),
            sender: "U-KES".to_owned(),
            sender_name: Some("Kes".to_owned()),
            sender_phone: None,
            sender_mail: None,
            ts: "2026-12-01T12:00:00+00:00".to_owned(),
            text: "Deploy finished.".to_owned(),
            attachments: Vec::new(),
        },
    ];

    eq! { ingest(&mut c, &initial).await.unwrap(), 3 };
    eq! { ingest(&mut c, &initial).await.unwrap(), 0 };

    let before: Vec<(i64, String, String, String, Value)> = rows! {
        c,
        "SELECT m.message_id, own.channel, m.key, m.text, m.attachments
         FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         ORDER BY own.channel"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { before.len(), 3 };

    let mut updated = initial.clone();
    updated[0].text = "Meeting moved to eleven.".to_owned();
    updated[1].text = "Attached is the final draft.".to_owned();
    updated[2].text = "Deploy finished and verified.".to_owned();

    eq! { ingest(&mut c, &updated).await.unwrap(), 3 };
    eq! { ingest(&mut c, &updated).await.unwrap(), 0 };

    let after: Vec<(i64, String, String, String, Value)> = rows! {
        c,
        "SELECT m.message_id, own.channel, m.key, m.text, m.attachments
         FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         ORDER BY own.channel"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { after.len(), 3 };
    for (b, a) in before.iter().zip(&after) {
        eq! { (b.0, &b.1, &b.2), (a.0, &a.1, &a.2) };
    }
    eq! { after[0].3, "Meeting moved to eleven." };
    eq! { after[1].3, "Attached is the final draft." };
    eq! { after[2].3, "Deploy finished and verified." };
}

#[derive(Clone)]
struct DiscordMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    pass: Arc<Mutex<u8>>,
    revoked: Arc<Mutex<bool>>,
}

fn handle_discord(
    State(state): State<DiscordMock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    if *state.revoked.lock().unwrap() {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"message": "Missing Access"})),
        )
            .into_response();
    }
    if auth.as_deref() != Some("Bot discord-bot-token-12345") {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"message": "Unauthorized"})),
        )
            .into_response();
    }
    match uri.path() {
        "/users/@me/guilds" => axum::Json(json!([{"id": "g-1", "name": "Hikers"}])).into_response(),
        "/guilds/g-1/channels" => axum::Json(json!([
            {"id": "c-text", "type": 0, "name": "trail-chat"},
            {"id": "c-dm", "type": 1, "name": "direct"},
            {"id": "c-voice", "type": 2, "name": "voice-lounge"},
            {"id": "c-news", "type": 5, "name": "updates"}
        ]))
        .into_response(),
        "/channels/c-text/messages" => {
            let pass = *state.pass.lock().unwrap();
            if pass == 1 {
                axum::Json(json!([{
                    "id": "5001",
                    "author": {"id": "u-1", "username": "mira", "global_name": "Mira Solen"},
                    "content": "Trail opens at dawn.",
                    "timestamp": "2026-12-01T08:00:00+00:00",
                    "attachments": [{"filename": "route.png", "content_type": "image/png", "url": "https://cdn.example.test/route.png"}]
                }]))
                .into_response()
            } else if query.get("after").map(String::as_str) == Some("5001") {
                axum::Json(json!([{
                    "id": "5002",
                    "author": {"id": "u-1", "username": "mira", "global_name": "Mira Solen"},
                    "content": "Bring headlamps.",
                    "timestamp": "2026-12-01T08:15:00+00:00",
                    "attachments": []
                }]))
                .into_response()
            } else {
                axum::Json(json!([])).into_response()
            }
        }
        "/channels/c-news/messages" => axum::Json(json!([])).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn discord_reader_uses_only_its_read_calls_skips_dms_and_resumes_from_last_message() {
    let db = support::database("channel_reader_discord");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"discord": true},
            "channel_readers": {"discord": {"item": "Discord Reader", "account": "u-rin"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Discord Reader", "credential", "discord-bot-token-12345")]).await;
    let mock = DiscordMock {
        calls: Arc::new(Mutex::new(Vec::new())),
        pass: Arc::new(Mutex::new(1)),
        revoked: Arc::new(Mutex::new(false)),
    };
    let base = start_mock(mock.clone(), handle_discord).await;
    let endpoints = Endpoints {
        discord: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    let r1 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:00:00Z"),
    )
    .await;
    eq! { r1.len(), 1 };
    eq! { (r1[0].channel, r1[0].messages, r1[0].written, r1[0].error_code), ("discord", 1, 1, None) };

    {
        let calls = mock.calls.lock().unwrap();
        let allowed = [
            "/users/@me/guilds",
            "/guilds/g-1/channels",
            "/channels/c-text/messages",
            "/channels/c-news/messages",
        ];
        for call in calls.iter() {
            eq! { call.method, Method::GET };
            assert!(
                allowed.contains(&call.path.as_str()),
                "unexpected Discord call: {} {}",
                call.method,
                call.path
            );
        }
        assert!(
            !calls
                .iter()
                .any(|c| c.path.contains("c-dm") || c.path.contains("c-voice"))
        );
    }

    *mock.pass.lock().unwrap() = 2;
    mock.calls.lock().unwrap().clear();
    let r2 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:10:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (1, 1, None) };
    {
        let calls = mock.calls.lock().unwrap();
        let msg_call = calls
            .iter()
            .find(|c| c.path == "/channels/c-text/messages")
            .unwrap();
        assert!(
            msg_call
                .query
                .as_deref()
                .unwrap_or("")
                .contains("after=5001")
        );
    }

    let stored: Vec<(String, String, String, Value)> = rows! {
        c,
        "SELECT own.key, m.key, m.text, m.attachments
         FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'discord' ORDER BY m.key"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq! { stored.len(), 2 };
    eq! { stored[0], ("u-rin".to_owned(), "5001".to_owned(), "Trail opens at dawn.".to_owned(), json!([{"name": "route.png", "kind": "image/png"}])) };
    eq! { stored[1], ("u-rin".to_owned(), "5002".to_owned(), "Bring headlamps.".to_owned(), json!([])) };

    *mock.revoked.lock().unwrap() = true;
    mock.calls.lock().unwrap().clear();
    let r3 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:20:00Z"),
    )
    .await;
    eq! { r3[0].error_code, Some("grant_refused") };

    let held: (Option<String>, bool) = c
        .query_one(
            "SELECT failed_code, held_at IS NOT NULL FROM channels.passes WHERE channel = 'discord' AND node = $1",
            &[&NODE],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { held, (Some("grant_refused".to_owned()), true) };

    mock.calls.lock().unwrap().clear();
    let r4 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:30:00Z"),
    )
    .await;
    assert!(r4[0].skipped_held);
    assert!(mock.calls.lock().unwrap().is_empty());
}

#[derive(Clone)]
struct MailMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    refusal: Arc<Mutex<Option<StatusCode>>>,
}

fn handle_mail(
    State(state): State<MailMock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    if let Some(status) = *state.refusal.lock().unwrap() {
        let body = json!({"error": {"code": status.as_u16()}});
        return (status, axum::Json(body)).into_response();
    }
    if auth.as_deref() != Some("Bearer mail-oauth-token-12345") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let body_b64 = URL_SAFE_NO_PAD.encode("See the attached invoice.");
    let sent_b64 = URL_SAFE_NO_PAD.encode("Thanks, received.");
    let shared_b64 = URL_SAFE_NO_PAD.encode("Group ticket update.");
    match uri.path() {
        "/gmail/v1/users/me/profile" => {
            axum::Json(json!({"emailAddress": "rin@example.test"})).into_response()
        }
        "/gmail/v1/users/me/messages" => match query.get("labelIds").map(String::as_str) {
            Some("INBOX") => axum::Json(json!({"messages": [{"id": "m-in", "threadId": "t-10"}, {"id": "m-shared", "threadId": "t-shared"}]}))
                .into_response(),
            Some("SENT") => axum::Json(json!({"messages": [{"id": "m-sent", "threadId": "t-10"}]})).into_response(),
            _ => axum::Json(json!({"messages": []})).into_response(),
        },
        "/gmail/v1/users/me/messages/m-in" => axum::Json(json!({
            "id": "m-in",
            "threadId": "t-10",
            "labelIds": ["INBOX"],
            "internalDate": "1764583200000",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [
                    {"name": "From", "value": "Mira Solen <mira@example.test>"},
                    {"name": "To", "value": "rin@example.test"},
                    {"name": "Subject", "value": "Invoice for trip"}
                ],
                "parts": [
                    {"mimeType": "text/plain", "filename": "", "body": {"data": body_b64}},
                    {"mimeType": "application/pdf", "filename": "invoice.pdf", "body": {"attachmentId": "att-1", "size": 9999}}
                ]
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-sent" => axum::Json(json!({
            "id": "m-sent",
            "threadId": "t-10",
            "labelIds": ["SENT"],
            "internalDate": "1764583800000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Rin Avel <rin@example.test>"},
                    {"name": "To", "value": "mira@example.test"},
                    {"name": "Subject", "value": "Re: Invoice for trip"}
                ],
                "body": {"data": sent_b64}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-shared" => axum::Json(json!({
            "id": "m-shared",
            "threadId": "t-shared",
            "labelIds": ["INBOX"],
            "internalDate": "1764584400000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Client <client@example.test>"},
                    {"name": "Delivered-To", "value": "team@example.test"},
                    {"name": "Subject", "value": "Support request"}
                ],
                "body": {"data": shared_b64}
            }
        }))
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn mail_reader_uses_only_its_read_calls_reads_a_shared_mailbox_and_keeps_attachment_name_and_kind()
 {
    let db = support::database("channel_reader_mail");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"mail": true},
            "channel_readers": {
                "mail": {
                    "item": "Mail Reader",
                    "shared_mailboxes": ["team@example.test"]
                }
            }
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Mail Reader", "credential", "mail-oauth-token-12345")]).await;
    let mock = MailMock {
        calls: Arc::new(Mutex::new(Vec::new())),
        refusal: Arc::default(),
    };
    let base = start_mock(mock.clone(), handle_mail).await;
    let endpoints = Endpoints {
        mail: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    let r1 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T10:30:00Z"),
    )
    .await;
    eq! { (r1[0].channel, r1[0].messages, r1[0].written, r1[0].error_code), ("mail", 3, 3, None) };

    {
        let calls = mock.calls.lock().unwrap();
        let allowed = [
            "/gmail/v1/users/me/profile",
            "/gmail/v1/users/me/messages",
            "/gmail/v1/users/me/messages/m-in",
            "/gmail/v1/users/me/messages/m-sent",
            "/gmail/v1/users/me/messages/m-shared",
        ];
        for call in calls.iter() {
            eq! { call.method, Method::GET };
            assert!(
                allowed.contains(&call.path.as_str()),
                "unexpected mail call: {} {}",
                call.method,
                call.path
            );
        }
    }

    let stored: Vec<(String, String, Option<String>, String, Value)> = rows! {
        c,
        "SELECT m.key, s.key, s.mail, m.text, m.attachments
         FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         JOIN channels.accounts s ON s.account_id = m.sender
         WHERE own.channel = 'mail' ORDER BY m.key"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { stored.len(), 3 };
    eq! { stored[0], ("m-in".to_owned(), "mira@example.test".to_owned(), Some("mira@example.test".to_owned()), "See the attached invoice.".to_owned(), json!([{"name": "invoice.pdf", "kind": "application/pdf"}])) };
    eq! { stored[1], ("m-sent".to_owned(), "rin@example.test".to_owned(), Some("rin@example.test".to_owned()), "Thanks, received.".to_owned(), json!([])) };
    eq! { (stored[2].0.as_str(), stored[2].1.as_str()), ("m-shared", "client@example.test") };

    // Pass 2 skips already-stored IDs and queries with `q=after:...`.
    mock.calls.lock().unwrap().clear();
    let r2 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T10:40:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (0, 0, None) };
    {
        let calls = mock.calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c| c.path.ends_with("/m-in") || c.path.ends_with("/m-sent"))
        );
        let list_call = calls
            .iter()
            .find(|c| c.path == "/gmail/v1/users/me/messages")
            .unwrap();
        assert!(
            list_call
                .query
                .as_deref()
                .unwrap_or("")
                .contains("after%3A")
        );
    }

    // Revoked grant records sign_in_refused and holds.
    *mock.refusal.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
    let r3 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T10:50:00Z"),
    )
    .await;
    eq! { r3[0].error_code, Some("sign_in_refused") };
    let held: bool = q1! { c, "SELECT held_at IS NOT NULL FROM channels.passes WHERE channel = 'mail' AND node = $1", NODE };
    assert!(held);
}

/// A refused sign-in alerts only where the account refused it and had taken it before (lina#1589).
#[tokio::test]
async fn only_a_sign_in_the_account_stopped_taking_is_an_alert() {
    let db = support::database("channel_reader_sign_in_alert");
    crate::helpers::set_agents(&db, &["alpha"]);
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;
    let settings =
        json!({"channels": {"mail": true}, "channel_readers": {"mail": {"item": "Mail Reader"}}});
    assert!(matches!(
        apply_settings(&s, settings).await,
        SettingsWrite::Written { .. }
    ));
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let vault = vault_with(&[("Mail Reader", "credential", "mail-oauth-token-12345")]).await;
    let empty = vault_with(&[]).await;
    let mock = MailMock {
        calls: Arc::default(),
        refusal: Arc::new(Mutex::new(Some(StatusCode::UNAUTHORIZED))),
    };
    let answers = Endpoints {
        mail: start_mock(mock.clone(), handle_mail).await,
        ..Endpoints::default()
    };
    // Bound and never listening: the port stays closed, and no other test can take it.
    let unopened = TcpSocket::new_v4().unwrap();
    unopened.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let closed = Endpoints {
        mail: format!("http://{}", unopened.local_addr().unwrap()),
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();
    let mut now = ts("2026-12-01T10:00:00Z");
    let mut pass_at = async |vault: Option<&Vault>, endpoints: &Endpoints| {
        now += chrono::Duration::minutes(10);
        let report = readers::run_once(&s, &os, vault, endpoints, &mut state, now).await;
        lina_core::upkeep::channel_notices(&s, now).await;
        report[0].error_code
    };
    let told = async || -> (i64, Vec<String>) {
        let notices = q1! { c, "SELECT count(*) FROM talk.notices WHERE kind = 'channel_failing' AND data -> 'held' = 'true'" };
        (
            notices,
            rows! { c, "SELECT title FROM public.outgoing WHERE kind = 'risk'" },
        )
    };
    let lift = async || passes::lift(&c, "mail", NODE).await.unwrap();
    let refuse = |status| *mock.refusal.lock().unwrap() = status;

    // It never worked, so nothing shows that a working sign-in stopped.
    eq! { pass_at(Some(&vault), &answers).await, Some("sign_in_refused") };
    eq! { told().await, (1, vec![]) };
    lift().await;
    refuse(None);
    eq! { pass_at(Some(&vault), &answers).await, None };

    // With no credential to send, no account was asked. A grant and a limit say nothing of the sign-in. The channel is
    // held all the same.
    let holds = [
        (None, None, "credential_missing"),
        (Some(&empty), None, "credential_missing"),
        (Some(&vault), Some(StatusCode::FORBIDDEN), "grant_refused"),
        (
            Some(&vault),
            Some(StatusCode::TOO_MANY_REQUESTS),
            "rate_limited",
        ),
    ];
    let mut held = 1;
    for (vault_then, status, code) in holds {
        refuse(status);
        eq! { pass_at(vault_then, &answers).await, Some(code) };
        held += 1;
        eq! { told().await, (held, vec![]), "{code}" };
        lift().await;
        refuse(None);
        eq! { pass_at(Some(&vault), &answers).await, None };
    }

    // A service or a vault that cannot be reached refused nothing, and the next pass tries again.
    let account = Account {
        vault: "tests".to_owned(),
        token: Secret::from("no-such-token".to_owned()),
    };
    let away = Vault::Op(Op::new(
        account,
        "/nonexistent".into(),
        "/nonexistent".into(),
    ));
    for (vault_then, endpoints, code) in [
        (&vault, &closed, "network_error"),
        (&vault, &answers, "http_error"),
        (&away, &answers, "vault_error"),
    ] {
        refuse(Some(StatusCode::SERVICE_UNAVAILABLE));
        eq! { pass_at(Some(vault_then), endpoints).await, Some(code) };
        eq! { told().await, (held, vec![]), "{code}" };
        let notices: i64 =
            q1! { c, "SELECT count(*) FROM talk.notices WHERE data ->> 'code' = $1", code };
        eq! { notices, 1, "{code}" };
        // Only a failure after a good pass is told, so without one the next code would show nothing.
        refuse(None);
        eq! { pass_at(Some(&vault), &answers).await, None };
    }

    refuse(Some(StatusCode::UNAUTHORIZED));
    eq! { pass_at(Some(&vault), &answers).await, Some("sign_in_refused") };
    let (notices, alerts) = told().await;
    eq! { notices, held + 1 };
    eq! { alerts, ["mail on core refused the reader: sign in refused. Reading stops until you lift the hold."] };
}

#[derive(Clone)]
struct SlackMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    pass: Arc<Mutex<u8>>,
    revoked: Arc<Mutex<bool>>,
}

fn handle_slack(
    State(state): State<SlackMock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    if *state.revoked.lock().unwrap() {
        return axum::Json(json!({"ok": false, "error": "token_revoked"})).into_response();
    }
    if auth.as_deref() != Some("Bearer xoxp-user-token-12345") {
        return axum::Json(json!({"ok": false, "error": "invalid_auth"})).into_response();
    }
    match uri.path() {
        "/auth.test" => axum::Json(json!({"ok": true, "user_id": "U-RIN"})).into_response(),
        "/users.conversations" => axum::Json(json!({
            "ok": true,
            "channels": [
                {"id": "C-ENG", "name": "engineering", "is_im": false},
                {"id": "D-MIRA", "user": "U-MIRA", "is_im": true}
            ]
        }))
        .into_response(),
        "/conversations.history" => {
            let pass = *state.pass.lock().unwrap();
            match query.get("channel").map(String::as_str) {
                Some("C-ENG") if pass == 1 => axum::Json(json!({
                    "ok": true,
                    "messages": [{
                        "ts": "1764586800.000100",
                        "user": "U-KES",
                        "text": "Build is green.",
                        "files": [{"name": "summary.csv", "mimetype": "text/csv"}]
                    }]
                }))
                .into_response(),
                Some("D-MIRA") if pass == 1 => axum::Json(json!({
                    "ok": true,
                    "messages": [{
                        "ts": "1764586900.000200",
                        "user": "U-MIRA",
                        "text": "Coffee at three?"
                    }]
                }))
                .into_response(),
                Some("D-MIRA")
                    if query.get("oldest").map(String::as_str) == Some("1764586900.000200") =>
                {
                    axum::Json(json!({
                        "ok": true,
                        "messages": [{
                            "ts": "1764587000.000300",
                            "user": "U-RIN",
                            "text": "Sounds good."
                        }]
                    }))
                    .into_response()
                }
                _ => axum::Json(json!({"ok": true, "messages": []})).into_response(),
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn slack_reader_uses_only_its_read_calls_reads_channels_and_dms_and_handles_revoked_grant() {
    let db = support::database("channel_reader_slack");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"slack": true},
            "channel_readers": {"slack": {"item": "Slack Reader", "field": "user_auth"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Slack Reader", "user_auth", "xoxp-user-token-12345")]).await;
    let mock = SlackMock {
        calls: Arc::new(Mutex::new(Vec::new())),
        pass: Arc::new(Mutex::new(1)),
        revoked: Arc::new(Mutex::new(false)),
    };
    let base = start_mock(mock.clone(), handle_slack).await;
    let endpoints = Endpoints {
        slack: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    let r1 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T12:10:00Z"),
    )
    .await;
    eq! { (r1[0].channel, r1[0].messages, r1[0].written, r1[0].error_code), ("slack", 2, 2, None) };

    {
        let calls = mock.calls.lock().unwrap();
        let allowed = [
            "/auth.test",
            "/users.conversations",
            "/conversations.history",
        ];
        for call in calls.iter() {
            eq! { call.method, Method::GET };
            assert!(
                allowed.contains(&call.path.as_str()),
                "unexpected Slack call: {} {}",
                call.method,
                call.path
            );
        }
    }

    *mock.pass.lock().unwrap() = 2;
    mock.calls.lock().unwrap().clear();
    let r2 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T12:20:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (1, 1, None) };
    {
        let calls = mock.calls.lock().unwrap();
        let dm_call = calls
            .iter()
            .find(|c| {
                c.path == "/conversations.history"
                    && c.query.as_deref().unwrap_or("").contains("channel=D-MIRA")
            })
            .unwrap();
        let q = dm_call.query.as_deref().unwrap_or("");
        assert!(q.contains("oldest=1764586900.000200") && q.contains("inclusive=false"));
    }

    let stored: Vec<(String, String, String, Value)> = rows! {
        c,
        "SELECT r.key, m.key, m.text, m.attachments
         FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'slack' ORDER BY m.key"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq! { stored.len(), 3 };
    eq! { stored[0], ("C-ENG".to_owned(), "1764586800.000100".to_owned(), "Build is green.".to_owned(), json!([{"name": "summary.csv", "kind": "text/csv"}])) };
    eq! { stored[1], ("D-MIRA".to_owned(), "1764586900.000200".to_owned(), "Coffee at three?".to_owned(), json!([])) };
    eq! { stored[2], ("D-MIRA".to_owned(), "1764587000.000300".to_owned(), "Sounds good.".to_owned(), json!([])) };

    *mock.revoked.lock().unwrap() = true;
    let r3 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T12:30:00Z"),
    )
    .await;
    eq! { r3[0].error_code, Some("sign_in_refused") };
    let held: bool = q1! { c, "SELECT held_at IS NOT NULL FROM channels.passes WHERE channel = 'slack' AND node = $1", NODE };
    assert!(held);
}

#[tokio::test]
async fn channel_reader_settings_require_vault_item_and_reject_inline_credentials() {
    let db = support::database("channel_reader_settings");
    let s = store(&db, 2).await;

    let bad = apply_settings(
        &s,
        json!({
            "channel_readers": {
                "discord": {"item": "Discord Reader", "account": "u-rin", "token": "never-in-settings"}
            }
        }),
    )
    .await;
    assert!(matches!(bad, SettingsWrite::Invalid(_)));

    let missing_account = apply_settings(
        &s,
        json!({
            "channel_readers": {
                "discord": {"item": "Discord Reader"}
            }
        }),
    )
    .await;
    assert!(matches!(missing_account, SettingsWrite::Invalid(_)));

    let missing_item = apply_settings(
        &s,
        json!({
            "channel_readers": {
                "slack": {}
            }
        }),
    )
    .await;
    assert!(matches!(missing_item, SettingsWrite::Invalid(_)));

    let good = apply_settings(
        &s,
        json!({
            "channels": {"discord": true, "mail": true, "slack": true},
            "channel_readers": {
                "discord": {"item": "Discord Reader", "account": "u-rin"},
                "mail": {"item": "Mail Reader", "shared_mailboxes": ["group@example.test"]},
                "slack": {"item": "Slack Reader", "field": "credential"}
            }
        }),
    )
    .await;
    assert!(matches!(good, SettingsWrite::Written { .. }));
}

#[derive(Clone)]
struct PagedMailMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
}

fn handle_paged_mail(
    State(state): State<PagedMailMock>,
    method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    match uri.path() {
        "/gmail/v1/users/me/profile" => {
            axum::Json(json!({"emailAddress": "rin@example.test"})).into_response()
        }
        "/gmail/v1/users/me/messages" => {
            match (
                query.get("labelIds").map(String::as_str),
                query.get("pageToken").map(String::as_str),
            ) {
                (Some("INBOX"), None) => axum::Json(json!({
                    "messages": [{"id": "m-newest", "threadId": "t-1"}],
                    "nextPageToken": "p2"
                }))
                .into_response(),
                (Some("INBOX"), Some("p2")) => {
                    axum::Json(json!({"messages": [{"id": "m-older", "threadId": "t-2"}]}))
                        .into_response()
                }
                (Some("SENT"), None) => {
                    axum::Json(json!({"messages": [{"id": "m-sent-oldest", "threadId": "t-3"}]}))
                        .into_response()
                }
                _ => axum::Json(json!({"messages": []})).into_response(),
            }
        }
        "/gmail/v1/users/me/messages/m-newest" => axum::Json(json!({
            "id": "m-newest",
            "threadId": "t-1",
            "labelIds": ["INBOX"],
            "internalDate": "1764586800000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Mira <mira@example.test>"},
                    {"name": "Subject", "value": "Newest"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Newest message")}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-older" => axum::Json(json!({
            "id": "m-older",
            "threadId": "t-2",
            "labelIds": ["INBOX"],
            "internalDate": "1764583200000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Tavi <tavi@example.test>"},
                    {"name": "Subject", "value": "Older"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Older message on page 2")}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-sent-oldest" => axum::Json(json!({
            "id": "m-sent-oldest",
            "threadId": "t-3",
            "labelIds": ["SENT"],
            "internalDate": "1764580000000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Rin <rin@example.test>"},
                    {"name": "Subject", "value": "Oldest sent"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Oldest sent message")}
            }
        }))
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn mail_reader_paginates_and_preserves_pending_ids_across_budget_exhaustion() {
    let db = support::database("channel_reader_mail_paged");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"mail": true},
            "channel_readers": {"mail": {"item": "Mail Reader"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Mail Reader", "credential", "mail-oauth-token-12345")]).await;
    let mock = PagedMailMock {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let base = start_mock(mock.clone(), handle_paged_mail).await;
    let endpoints = Endpoints {
        mail: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    // Pass 1 (budget 4): Profile + INBOX p1 + INBOX p2 + SENT p1. No budget left for GetMessage.
    let r1 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        4,
        ts("2026-12-01T13:00:00Z"),
    )
    .await;
    eq! { (r1[0].messages, r1[0].written, r1[0].error_code), (0, 0, None) };
    assert!(state.mail.drain.is_some());
    assert!(
        mock.calls.lock().unwrap().iter().any(|call| call
            .query
            .as_deref()
            .unwrap_or("")
            .contains("pageToken=p2"))
    );

    // Pass 2 (budget 2): Profile + GetMessage(m-newest). Ingests the newest timestamp first while
    // retaining older pending IDs instead of skipping them via `after:<newest>`.
    let r2 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        2,
        ts("2026-12-01T13:10:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (1, 1, None) };
    assert!(state.mail.drain.is_some());

    // Pass 3 (budget 3): Profile + GetMessage(m-older) + GetMessage(m-sent-oldest). Drain finishes.
    let r3 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T13:20:00Z"),
    )
    .await;
    eq! { (r3[0].messages, r3[0].written, r3[0].error_code), (2, 2, None) };
    assert!(state.mail.drain.is_none());

    let keys: Vec<String> = rows! {
        c,
        "SELECT m.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'mail' ORDER BY m.ts"
    };
    eq! { keys, vec!["m-sent-oldest", "m-older", "m-newest"] };
}

#[derive(Clone)]
struct PagedSlackMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
}

fn handle_paged_slack(
    State(state): State<PagedSlackMock>,
    method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    match uri.path() {
        "/auth.test" => axum::Json(json!({"ok": true, "user_id": "U-RIN"})).into_response(),
        "/users.conversations" => axum::Json(json!({
            "ok": true,
            "channels": [{"id": "C-BIG", "name": "big-room", "is_im": false}]
        }))
        .into_response(),
        "/conversations.history" => {
            if query.contains_key("oldest") {
                return axum::Json(json!({"ok": true, "messages": [], "has_more": false}))
                    .into_response();
            }
            match query.get("cursor").map(String::as_str) {
                None => axum::Json(json!({
                    "ok": true,
                    "messages": [{
                        "ts": "1764587200.000200",
                        "user": "U-KES",
                        "text": "Newer page message."
                    }],
                    "has_more": true,
                    "response_metadata": {"next_cursor": "page-2"}
                }))
                .into_response(),
                Some("page-2") => axum::Json(json!({
                    "ok": true,
                    "messages": [{
                        "ts": "1764587100.000100",
                        "user": "U-MIRA",
                        "text": "Older page message."
                    }],
                    "has_more": false,
                    "response_metadata": {"next_cursor": ""}
                }))
                .into_response(),
                _ => axum::Json(json!({"ok": true, "messages": []})).into_response(),
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn slack_reader_drains_history_pages_before_advancing_oldest() {
    let db = support::database("channel_reader_slack_paged");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"slack": true},
            "channel_readers": {"slack": {"item": "Slack Reader"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Slack Reader", "credential", "xoxp-user-token-12345")]).await;
    let mock = PagedSlackMock {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let base = start_mock(mock.clone(), handle_paged_slack).await;
    let endpoints = Endpoints {
        slack: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    // Pass 1 (budget 3): auth.test + users.conversations + page 1 of C-BIG (has_more=true).
    let r1 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T14:00:00Z"),
    )
    .await;
    eq! { (r1[0].messages, r1[0].written, r1[0].error_code), (1, 1, None) };
    assert!(state.slack.pending_rooms.contains_key("C-BIG"));

    // Pass 2 (budget 3): resumes C-BIG with cursor=page-2 and original oldest=None (not 1764587200).
    mock.calls.lock().unwrap().clear();
    let r2 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T14:10:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (1, 1, None) };
    assert!(state.slack.pending_rooms.is_empty());
    {
        let calls = mock.calls.lock().unwrap();
        let hist = calls
            .iter()
            .find(|call| call.path == "/conversations.history")
            .unwrap();
        let q = hist.query.as_deref().unwrap_or("");
        assert!(q.contains("cursor=page-2"));
        assert!(!q.contains("oldest="));
    }

    // Pass 3: room is drained, so next pass advances to oldest=1764587200.000200.
    mock.calls.lock().unwrap().clear();
    let r3 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T14:20:00Z"),
    )
    .await;
    eq! { (r3[0].messages, r3[0].written, r3[0].error_code), (0, 0, None) };
    {
        let calls = mock.calls.lock().unwrap();
        let hist = calls
            .iter()
            .find(|call| call.path == "/conversations.history")
            .unwrap();
        let q = hist.query.as_deref().unwrap_or("");
        assert!(q.contains("oldest=1764587200.000200"));
        assert!(!q.contains("cursor="));
    }

    let keys: Vec<String> = rows! {
        c,
        "SELECT m.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'slack' ORDER BY m.key"
    };
    eq! { keys, vec!["1764587100.000100", "1764587200.000200"] };
}

#[derive(Clone)]
struct DiscordExtractMock {
    pass: Arc<Mutex<u8>>,
}

fn handle_discord_extract(
    State(state): State<DiscordExtractMock>,
    _method: Method,
    uri: Uri,
    _headers: HeaderMap,
    _query: HashMap<String, String>,
) -> Response {
    match uri.path() {
        "/users/@me/guilds" => axum::Json(json!([{"id": "g-1", "name": "Hikers"}])).into_response(),
        "/guilds/g-1/channels" => {
            axum::Json(json!([{"id": "c-team", "type": 0, "name": "team"}])).into_response()
        }
        "/channels/c-team/messages" => {
            let pass = *state.pass.lock().unwrap();
            if pass == 1 {
                axum::Json(json!([
                    {
                        "id": "6001",
                        "author": {"id": "u-rin", "username": "rin", "global_name": "Rin Avel"},
                        "content": "We are meeting at nine.",
                        "timestamp": "2026-12-01T08:00:00+00:00",
                        "attachments": []
                    }
                ]))
                .into_response()
            } else {
                axum::Json(json!([
                    {
                        "id": "6002",
                        "author": {"id": "u-mira", "username": "mira", "global_name": "Mira Solen"},
                        "content": "Trail map is ready.",
                        "timestamp": "2099-01-01T10:00:00+00:00",
                        "attachments": []
                    }
                ]))
                .into_response()
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn discord_reader_associates_rooms_with_owner_account_for_extraction() {
    let db = support::database("channel_reader_discord_extract");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"discord": true},
            "channel_readers": {"discord": {"item": "Discord Reader", "account": "u-rin"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Discord Reader", "credential", "discord-bot-token-12345")]).await;
    let mock = DiscordExtractMock {
        pass: Arc::new(Mutex::new(1)),
    };
    let base = start_mock(mock.clone(), handle_discord_extract).await;
    let endpoints = Endpoints {
        discord: base,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    // Pass 1 establishes read_since on own account `u-rin` and records `u-rin` participating in c-team.
    let r1 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:00:00Z"),
    )
    .await;
    eq! { (r1[0].written, r1[0].error_code), (1, None) };

    // Pass 2 ingests a live message (ts > read_since) from Mira in c-team.
    *mock.pass.lock().unwrap() = 2;
    let r2 = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        ts("2026-12-01T09:10:00Z"),
    )
    .await;
    eq! { (r2[0].written, r2[0].error_code), (1, None) };

    let next: Option<(String, String)> = shared(&s, async |tx| {
        Ok(tx
            .query_opt("SELECT text, origin FROM channels.extract_next('UTC')", &[])
            .await?
            .map(|r| (r.get(0), r.get(1))))
    })
    .await;
    eq! {
        next,
        Some((
            "Trail map is ready.".to_owned(),
            "discord:Mira Solen in Hikers / #team".to_owned(),
        ))
    };
}

fn handle_multi_room_slack(
    _state: State<()>,
    _method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    match uri.path() {
        "/auth.test" => axum::Json(json!({"ok": true, "user_id": "U-RIN"})).into_response(),
        "/users.conversations" => axum::Json(json!({
            "ok": true,
            "channels": [
                {"id": "C-1", "name": "one", "is_im": false},
                {"id": "C-2", "name": "two", "is_im": false},
                {"id": "C-3", "name": "three", "is_im": false}
            ]
        }))
        .into_response(),
        "/conversations.history" => {
            if query.contains_key("oldest") {
                return axum::Json(json!({"ok": true, "messages": []})).into_response();
            }
            match query.get("channel").map(String::as_str) {
                Some("C-1") => axum::Json(json!({
                    "ok": true,
                    "messages": [{"ts": "1764586801.000100", "user": "U-A", "text": "Room 1"}]
                }))
                .into_response(),
                Some("C-2") => axum::Json(json!({
                    "ok": true,
                    "messages": [{"ts": "1764586802.000100", "user": "U-B", "text": "Room 2"}]
                }))
                .into_response(),
                Some("C-3") => axum::Json(json!({
                    "ok": true,
                    "messages": [{"ts": "1764586803.000100", "user": "U-C", "text": "Room 3"}]
                }))
                .into_response(),
                _ => axum::Json(json!({"ok": true, "messages": []})).into_response(),
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn handle_multi_room_discord(
    _state: State<()>,
    _method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    match uri.path() {
        "/users/@me/guilds" => axum::Json(json!([
            {"id": "g-1", "name": "Alpha"},
            {"id": "g-2", "name": "Beta"}
        ]))
        .into_response(),
        "/guilds/g-1/channels" => axum::Json(json!([
            {"id": "c-1", "type": 0, "name": "one"},
            {"id": "c-2", "type": 0, "name": "two"}
        ]))
        .into_response(),
        "/guilds/g-2/channels" => {
            axum::Json(json!([{"id": "c-3", "type": 0, "name": "three"}])).into_response()
        }
        "/channels/c-1/messages" if !query.contains_key("after") => axum::Json(json!([{
            "id": "7001",
            "author": {"id": "u-a", "username": "alice"},
            "content": "Alpha 1",
            "timestamp": "2026-12-01T08:01:00+00:00",
            "attachments": []
        }]))
        .into_response(),
        "/channels/c-2/messages" if !query.contains_key("after") => axum::Json(json!([{
            "id": "7002",
            "author": {"id": "u-b", "username": "bob"},
            "content": "Alpha 2",
            "timestamp": "2026-12-01T08:02:00+00:00",
            "attachments": []
        }]))
        .into_response(),
        "/channels/c-3/messages" if !query.contains_key("after") => axum::Json(json!([{
            "id": "7003",
            "author": {"id": "u-c", "username": "carol"},
            "content": "Beta 3",
            "timestamp": "2026-12-01T08:03:00+00:00",
            "attachments": []
        }]))
        .into_response(),
        _ => axum::Json(json!([])).into_response(),
    }
}

#[tokio::test]
async fn slack_and_discord_resume_room_traversal_when_call_budget_exhausts() {
    let db = support::database("channel_reader_traversal");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"discord": true, "slack": true},
            "channel_readers": {
                "discord": {"item": "Discord Reader", "account": "u-rin"},
                "slack": {"item": "Slack Reader"}
            }
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[
        ("Discord Reader", "credential", "discord-bot-token-12345"),
        ("Slack Reader", "credential", "xoxp-user-token-12345"),
    ])
    .await;
    let endpoints = Endpoints {
        discord: start_mock((), handle_multi_room_discord).await,
        slack: start_mock((), handle_multi_room_slack).await,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    // Budget 3 allows only 1 room history fetch per pass for both Discord and Slack.
    for minute in [0, 10, 20] {
        let reports = readers::run_once_with_budget(
            &s,
            &os,
            Some(&vault),
            &endpoints,
            &mut state,
            3,
            ts(&format!("2026-12-01T15:{minute:02}:00Z")),
        )
        .await;
        eq! { reports.len(), 2 };
        for r in reports {
            eq! { (r.written, r.error_code), (1, None) };
        }
    }

    let discord_rooms: Vec<String> = rows! {
        c,
        "SELECT r.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'discord' ORDER BY r.key"
    };
    eq! { discord_rooms, vec!["c-1", "c-2", "c-3"] };

    let slack_rooms: Vec<String> = rows! {
        c,
        "SELECT r.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'slack' ORDER BY r.key"
    };
    eq! { slack_rooms, vec!["C-1", "C-2", "C-3"] };
}

fn handle_deleted_mail(
    _state: State<()>,
    _method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    match uri.path() {
        "/gmail/v1/users/me/profile" => {
            axum::Json(json!({"emailAddress": "rin@example.test"})).into_response()
        }
        "/gmail/v1/users/me/messages" => match query.get("labelIds").map(String::as_str) {
            Some("INBOX") => axum::Json(json!({
                "messages": [{"id": "m-gone-1", "threadId": "t-gone-1"}, {"id": "m-alive", "threadId": "t-alive"}, {"id": "m-gone-2", "threadId": "t-gone-2"}]
            }))
            .into_response(),
            Some("SENT") => axum::Json(json!({"messages": []})).into_response(),
            _ => axum::Json(json!({"messages": []})).into_response(),
        },
        "/gmail/v1/users/me/messages/m-alive" => axum::Json(json!({
            "id": "m-alive",
            "threadId": "t-alive",
            "labelIds": ["INBOX"],
            "internalDate": "1764586800000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Mira <mira@example.test>"},
                    {"name": "Subject", "value": "Still here"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Delivered after deleted message.")}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-gone-1" | "/gmail/v1/users/me/messages/m-gone-2" => (
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({"error": {"code": 404, "message": "Requested entity was not found."}}),
            ),
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn mail_reader_skips_permanently_deleted_pending_messages_and_finishes_drain() {
    let db = support::database("channel_reader_mail_deleted");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"mail": true},
            "channel_readers": {"mail": {"item": "Mail Reader"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Mail Reader", "credential", "mail-oauth-token-12345")]).await;
    let endpoints = Endpoints {
        mail: start_mock((), handle_deleted_mail).await,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    // Pass 1 (budget 3): Profile + INBOX + SENT queues [m-gone-1, m-alive, m-gone-2].
    let r1 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T16:00:00Z"),
    )
    .await;
    eq! { (r1[0].messages, r1[0].written, r1[0].error_code), (0, 0, None) };
    assert!(state.mail.drain.is_some());

    // Pass 2 (budget 3): Profile + m-gone-1 (404 skipped) + m-alive (ingested).
    let r2 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        3,
        ts("2026-12-01T16:10:00Z"),
    )
    .await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (1, 1, None) };
    assert_eq!(
        state.mail.drain.as_ref().map(|d| d
            .pending_ids
            .iter()
            .map(|mail| mail.id.as_str())
            .collect::<Vec<_>>()),
        Some(vec!["m-gone-2"])
    );

    let path = crate::helpers::tmp_dir("mail_gap").join("channel-readers-state.json");
    state.save(&path).unwrap();
    let mut state = ReaderState::load(&path);
    // Pass 3 (budget 2): Profile + m-gone-2 (404 skipped); drain completes with 0 written.
    let r3 = readers::run_once_with_budget(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        2,
        ts("2026-12-01T16:20:00Z"),
    )
    .await;
    eq! { (r3[0].messages, r3[0].written, r3[0].error_code), (0, 0, None) };
    assert!(state.mail.drain.is_none());

    let keys: Vec<String> = rows! {
        c,
        "SELECT m.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'mail' ORDER BY m.key"
    };
    eq! { keys, vec!["m-alive"] };
    state.save(&path).unwrap();
    let saved = crate::helpers::read_json(&path);
    assert_eq!(
        saved["mail"]["last_gap"],
        json!({
            "after": null,
            "before": ts("2026-12-01T16:00:00Z").timestamp(),
            "unavailable": 2
        })
    );
}

#[derive(Clone)]
struct BoundedMailMock {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    late_inbox_arrived: Arc<Mutex<bool>>,
}

fn parse_mail_bounds(q: Option<&str>) -> (Option<i64>, Option<i64>) {
    let mut after = None;
    let mut before = None;
    for part in q.unwrap_or("").split_whitespace() {
        if let Some(v) = part.strip_prefix("after:") {
            after = v.parse().ok();
        } else if let Some(v) = part.strip_prefix("before:") {
            before = v.parse().ok();
        }
    }
    (after, before)
}

fn handle_bounded_mail(
    State(state): State<BoundedMailMock>,
    method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    state.calls.lock().unwrap().push(RecordedCall {
        method,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
    });
    // Cycle 1 starts at 1764590000 (2026-12-01T11:53:20Z).
    // - m-in-early: 1764589900 (INBOX, before cycle 1 upper bound)
    // - m-in-late:  1764590005 (INBOX, arrives after INBOX was listed in cycle 1)
    // - m-sent-new: 1764590010 (SENT, newer than m-in-late)
    let (after, before) = parse_mail_bounds(query.get("q").map(String::as_str));
    let in_window =
        |secs: i64| after.is_none_or(|lo| secs > lo) && before.is_none_or(|hi| secs < hi);
    match uri.path() {
        "/gmail/v1/users/me/profile" => {
            axum::Json(json!({"emailAddress": "rin@example.test"})).into_response()
        }
        "/gmail/v1/users/me/messages" => match query.get("labelIds").map(String::as_str) {
            Some("INBOX") => {
                let mut ids = Vec::new();
                if in_window(1764589900) {
                    ids.push(json!({"id": "m-in-early", "threadId": "t-1"}));
                }
                if *state.late_inbox_arrived.lock().unwrap() && in_window(1764590005) {
                    ids.push(json!({"id": "m-in-late", "threadId": "t-2"}));
                }
                axum::Json(json!({"messages": ids})).into_response()
            }
            Some("SENT") => {
                // Return m-sent-new even if server clock skew or ordering includes it during cycle 1,
                // as well as when inside the window, to prove watermark advances to drain.before
                // instead of the maximum ingested timestamp.
                let mut ids = Vec::new();
                if after.is_none() || in_window(1764590010) {
                    ids.push(json!({"id": "m-sent-new", "threadId": "t-3"}));
                }
                axum::Json(json!({"messages": ids})).into_response()
            }
            _ => axum::Json(json!({"messages": []})).into_response(),
        },
        "/gmail/v1/users/me/messages/m-in-early" => axum::Json(json!({
            "id": "m-in-early",
            "threadId": "t-1",
            "labelIds": ["INBOX"],
            "internalDate": "1764589900000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Mira <mira@example.test>"},
                    {"name": "Subject", "value": "Early"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Early inbox message")}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-in-late" => axum::Json(json!({
            "id": "m-in-late",
            "threadId": "t-2",
            "labelIds": ["INBOX"],
            "internalDate": "1764590005000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Tavi <tavi@example.test>"},
                    {"name": "Subject", "value": "Late arrival"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Arrived after INBOX listing")}
            }
        }))
        .into_response(),
        "/gmail/v1/users/me/messages/m-sent-new" => axum::Json(json!({
            "id": "m-sent-new",
            "threadId": "t-3",
            "labelIds": ["SENT"],
            "internalDate": "1764590010000",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Rin <rin@example.test>"},
                    {"name": "Subject", "value": "Newer sent"}
                ],
                "body": {"data": URL_SAFE_NO_PAD.encode("Sent after late inbox message")}
            }
        }))
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn mail_reader_bounds_drain_cycle_with_shared_upper_watermark() {
    let db = support::database("channel_reader_mail_bounded");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;

    let res = apply_settings(
        &s,
        json!({
            "channels": {"mail": true},
            "channel_readers": {"mail": {"item": "Mail Reader"}}
        }),
    )
    .await;
    assert!(matches!(res, SettingsWrite::Written { .. }));

    let vault = vault_with(&[("Mail Reader", "credential", "mail-oauth-token-12345")]).await;
    let mock = BoundedMailMock {
        calls: Arc::new(Mutex::new(Vec::new())),
        late_inbox_arrived: Arc::new(Mutex::new(false)),
    };
    let endpoints = Endpoints {
        mail: start_mock(mock.clone(), handle_bounded_mail).await,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();

    let t1 = DateTime::<Utc>::from_timestamp(1_764_590_000, 0).unwrap();
    let t2 = DateTime::<Utc>::from_timestamp(1_764_590_600, 0).unwrap();
    let t3 = DateTime::<Utc>::from_timestamp(1_764_591_200, 0).unwrap();

    // Pass 1 (budget 2): Profile + INBOX list only. Records shared upper bound `before = t1`.
    let r1 =
        readers::run_once_with_budget(&s, &os, Some(&vault), &endpoints, &mut state, 2, t1).await;
    eq! { (r1[0].messages, r1[0].written, r1[0].error_code), (0, 0, None) };
    eq! { state.mail.drain.as_ref().map(|d| d.before), Some(1_764_590_000) };

    // An INBOX message arrives at t1 + 5 after INBOX listing finished.
    *mock.late_inbox_arrived.lock().unwrap() = true;

    // Pass 2 (at t2): finishes cycle 1 (SENT list + GetMessage for m-in-early and m-sent-new).
    // SENT must still be queried with cycle 1's `before:(t1 + 1)`, and completing cycle 1 must
    // advance `watermark` to `t1` rather than m-sent-new's timestamp (t1 + 10).
    let r2 =
        readers::run_once_with_budget(&s, &os, Some(&vault), &endpoints, &mut state, 10, t2).await;
    eq! { (r2[0].messages, r2[0].written, r2[0].error_code), (2, 2, None) };
    assert!(state.mail.drain.is_none());
    eq! { state.mail.watermark, Some(1_764_590_000) };

    {
        let calls = mock.calls.lock().unwrap();
        let list_queries: Vec<String> = calls
            .iter()
            .filter(|call| call.path == "/gmail/v1/users/me/messages")
            .filter_map(|call| call.query.clone())
            .collect();
        eq! { list_queries.len(), 2 };
        for q in &list_queries {
            assert!(
                q.contains("before%3A1764590001"),
                "expected shared cycle 1 upper bound in query: {q}"
            );
        }
    }

    // Pass 3 (cycle 2 at t3): starts from `after:(t1 - 1)` so m-in-late (t1 + 5) is not skipped
    // even though m-sent-new (t1 + 10) was already stored in cycle 1.
    mock.calls.lock().unwrap().clear();
    let r3 =
        readers::run_once_with_budget(&s, &os, Some(&vault), &endpoints, &mut state, 10, t3).await;
    eq! { (r3[0].messages, r3[0].written, r3[0].error_code), (1, 1, None) };
    eq! { state.mail.watermark, Some(1_764_591_200) };
    {
        let calls = mock.calls.lock().unwrap();
        let list_queries: Vec<String> = calls
            .iter()
            .filter(|call| call.path == "/gmail/v1/users/me/messages")
            .filter_map(|call| call.query.clone())
            .collect();
        eq! { list_queries.len(), 2 };
        for q in &list_queries {
            assert!(
                q.contains("after%3A1764589999") && q.contains("before%3A1764591201"),
                "expected cycle 2 bounds in query: {q}"
            );
        }
    }

    let keys: Vec<String> = rows! {
        c,
        "SELECT m.key FROM channels.messages m
         JOIN channels.rooms r USING (room_id)
         JOIN channels.accounts own ON own.account_id = r.account_id
         WHERE own.channel = 'mail' ORDER BY m.ts"
    };
    eq! { keys, vec!["m-in-early", "m-in-late", "m-sent-new"] };
}

#[tokio::test]
async fn mail_requires_a_list_read_and_resumes_from_the_last_success() {
    let db = support::database("mail_read_proof");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;
    let settings =
        json!({"channels":{"mail":true},"channel_readers":{"mail":{"item":"Mail Reader"}}});
    assert!(matches!(
        apply_settings(&s, settings).await,
        SettingsWrite::Written { .. }
    ));
    crate::helpers::set_agents(&db, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let vault = vault_with(&[("Mail Reader", "credential", "test-reader-value")]).await;
    let mut endpoints = Endpoints {
        mail: start_mock((), |_, _, uri, _, _| {
            let data = if uri.path().ends_with("/profile") {
                json!({"emailAddress":"rin@example.test"})
            } else {
                json!({"resultSizeEstimate":0})
            };
            axum::Json(data).into_response()
        })
        .await,
        ..Endpoints::default()
    };
    let mut state = ReaderState::default();
    let start = DateTime::from_timestamp(1_764_590_000, 0).unwrap();
    let first = readers::run_once(&s, &os, Some(&vault), &endpoints, &mut state, start).await;
    assert_eq!(first[0].error_code, None);
    assert_eq!(state.mail.watermark, Some(start.timestamp()));
    endpoints.mail = start_mock((), |_, _, _, _, _| {
        axum::Json(json!({"emailAddress":"rin@example.test"})).into_response()
    })
    .await;
    let health = "SELECT extract(epoch FROM good_at)::bigint, failed_at > good_at
                  FROM channels.passes WHERE channel = 'mail' AND node = 'core'";
    for attempt in 1..=4 {
        let now = start + chrono::Duration::minutes(attempt * 10);
        let pass = readers::run_once(&s, &os, Some(&vault), &endpoints, &mut state, now).await;
        assert_eq!(pass[0].error_code, Some("bad_response"));
        assert_eq!(state.mail.watermark, Some(start.timestamp()));
        let row = c.query_one(health, &[]).await.unwrap();
        assert_eq!(row.get::<_, i64>(0), start.timestamp());
        assert!(row.get::<_, bool>(1));
        lina_core::upkeep::channel_notices(&s, now).await;
        let notice = c
            .query_one("SELECT kind, data FROM talk.notices", &[])
            .await
            .unwrap();
        assert_eq!(notice.get::<_, String>(0), "channel_failing");
        assert_eq!(notice.get::<_, Value>(1)["channel"], "mail");
    }
    let mock = BoundedMailMock {
        calls: Default::default(),
        late_inbox_arrived: Arc::new(Mutex::new(true)),
    };
    endpoints.mail = start_mock(mock, handle_bounded_mail).await;
    let recovered = start + chrono::Duration::minutes(50);
    let pass = readers::run_once(&s, &os, Some(&vault), &endpoints, &mut state, recovered).await;
    assert_eq!(pass[0].written, 2);
    assert_eq!(state.mail.watermark, Some(recovered.timestamp()));
    let row = c.query_one(health, &[]).await.unwrap();
    assert_eq!(row.get::<_, i64>(0), recovered.timestamp());
    assert!(!row.get::<_, bool>(1));
}

#[tokio::test]
async fn mail_cursor_only_resumes_for_the_verified_profile() {
    let db = support::database("mail_profile_resume");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let c = owner(&db).await;
    let settings =
        json!({"channels":{"mail":true},"channel_readers":{"mail":{"item":"Mail Reader"}}});
    assert!(matches!(
        apply_settings(&s, settings).await,
        SettingsWrite::Written { .. }
    ));
    crate::helpers::set_agents(&db, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let vault = vault_with(&[("Mail Reader", "credential", "test-reader-value")]).await;
    let mock = BoundedMailMock {
        calls: Default::default(),
        late_inbox_arrived: Arc::new(Mutex::new(false)),
    };
    let profile = Arc::new(Mutex::new("rin@example.test"));
    let endpoints = Endpoints {
        mail: start_mock(
            (mock.clone(), profile.clone()),
            |State((mock, profile)), method, uri, headers, query| {
                if uri.path().ends_with("/profile") {
                    return axum::Json(json!({"emailAddress":*profile.lock().unwrap()}))
                        .into_response();
                }
                handle_bounded_mail(State(mock), method, uri, headers, query)
            },
        )
        .await,
        ..Endpoints::default()
    };
    let start = DateTime::from_timestamp(1_764_590_000, 0).unwrap();
    let mut state = ReaderState::default();
    let first =
        readers::run_once_with_budget(&s, &os, Some(&vault), &endpoints, &mut state, 2, start)
            .await;
    assert_eq!(first[0].error_code, None);
    assert_eq!(mock.calls.lock().unwrap().len(), 1);
    let saved = serde_json::to_string(&state).unwrap();
    assert!(!saved.contains("rin@example.test"));
    let mut state: ReaderState = serde_json::from_str(&saved).unwrap();
    for (i, account) in [
        "other@example.test",
        "   ",
        "other@example.test",
        "other@example.test",
    ]
    .into_iter()
    .enumerate()
    {
        *profile.lock().unwrap() = account;
        let now = start + chrono::Duration::minutes((i as i64 + 1) * 10);
        let pass = readers::run_once(&s, &os, Some(&vault), &endpoints, &mut state, now).await;
        assert_eq!(
            mock.calls.lock().unwrap().len(),
            1,
            "a different or unknown account used the pending cursor"
        );
        assert!(pass[0].error_code.is_some());
        assert_eq!(serde_json::to_string(&state).unwrap(), saved);
        lina_core::upkeep::channel_notices(&s, now).await;
        let row = c
            .query_one(
                "SELECT extract(epoch FROM good_at)::bigint, failed_at > good_at,
                    (SELECT count(*) FROM talk.notices WHERE kind='channel_failing')
             FROM channels.passes WHERE channel='mail' AND node='core'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, i64>(0), start.timestamp());
        assert!(row.get::<_, bool>(1));
        assert_eq!(row.get::<_, i64>(2), 1);
    }
    *profile.lock().unwrap() = " RIN@example.test ";
    let resumed = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        start + chrono::Duration::minutes(50),
    )
    .await;
    assert_eq!(resumed[0].written, 2);
    assert_eq!(state.mail.watermark, Some(start.timestamp()));
    assert!(state.mail.drain.is_none());

    let completed = state.clone();
    let calls = mock.calls.lock().unwrap().len();
    *profile.lock().unwrap() = "other@example.test";
    let changed = readers::run_once(
        &s,
        &os,
        Some(&vault),
        &endpoints,
        &mut state,
        start + chrono::Duration::minutes(60),
    )
    .await;
    assert!(changed[0].error_code.is_some());
    assert_eq!(mock.calls.lock().unwrap().len(), calls);
    assert_eq!(state, completed);
}

#[tokio::test]
async fn mail_cursor_does_not_skip_ids_stored_for_another_account() {
    let db = support::database("mail_profile_history");
    let s = store(&db, 2).await;
    let os = owner_store_for(&db).await;
    let mut c = owner(&db).await;
    let settings =
        json!({"channels":{"mail":true},"channel_readers":{"mail":{"item":"Mail Reader"}}});
    assert!(matches!(
        apply_settings(&s, settings).await,
        SettingsWrite::Written { .. }
    ));
    let vault = vault_with(&[("Mail Reader", "credential", "test-reader-value")]).await;
    let other = ChannelMessage {
        channel: "mail".into(),
        account: "other@example.test".into(),
        room: "t-1".into(),
        room_name: None,
        id: "m-in-early".into(),
        sender: "sender@example.test".into(),
        sender_name: None,
        sender_phone: None,
        sender_mail: None,
        ts: "2026-12-01T11:00:00Z".into(),
        text: "Other inbox".into(),
        attachments: Vec::new(),
    };
    assert_eq!(ingest(&mut c, &[other]).await.unwrap(), 1);
    let mock = BoundedMailMock {
        calls: Default::default(),
        late_inbox_arrived: Arc::new(Mutex::new(false)),
    };
    let endpoints = Endpoints {
        mail: start_mock(mock, handle_bounded_mail).await,
        ..Endpoints::default()
    };
    let mut state: ReaderState = serde_json::from_value(json!({"mail": {
        "watermark": 1764599999,
        "last_gap": {"after":null,"before":1764599999,"unavailable":1}
    }}))
    .unwrap();
    let start = DateTime::from_timestamp(1_764_590_000, 0).unwrap();
    let pass = readers::run_once(&s, &os, Some(&vault), &endpoints, &mut state, start).await;
    assert_eq!(pass[0].written, 2);
    assert_eq!(state.mail.watermark, Some(start.timestamp()));
    assert!(state.mail.last_gap.is_none());
    let rows = c
        .query(
            "SELECT a.key FROM channels.messages m
         JOIN channels.rooms r USING(room_id)
         JOIN channels.accounts a ON a.account_id=r.account_id
         WHERE m.key='m-in-early' ORDER BY a.key",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.get::<_, &str>(0))
            .collect::<Vec<_>>(),
        ["other@example.test", "rin@example.test"]
    );
}

/// Leaves a room out with the command the owner uses, after making sure it is known.
async fn leave_out(c: &mut Client, channel: &str, account: &str, room: &str) {
    c.execute(
        "WITH own AS (
             INSERT INTO channels.accounts (channel, key, read_since) VALUES ($1, $2, now())
             ON CONFLICT (channel, key) DO UPDATE SET read_since = excluded.read_since RETURNING account_id)
         INSERT INTO channels.rooms (account_id, key) SELECT account_id, $3 FROM own ON CONFLICT DO NOTHING",
        &[&channel, &account, &room],
    )
    .await
    .unwrap();
    lina_core::channels::intake::leave_out(c, channel, account, room)
        .await
        .unwrap();
}

/// Slack, Discord and mail in one: two rooms each, `out` and `in`. A Slack room has two pages. Each message call names
/// its room, and `trap` holds the answer of the first one.
#[derive(Clone)]
struct RoomsMock {
    calls: Arc<Mutex<Vec<String>>>,
    /// The calls that list rooms or message ids, apart from the calls for messages.
    lists: Arc<Mutex<Vec<String>>>,
    /// The path and the query of every call.
    asked: Arc<Mutex<Vec<String>>>,
    trap: Arc<Mutex<Option<std::sync::mpsc::Sender<std::sync::mpsc::Sender<()>>>>>,
    /// The thread ids a list names. An older account or a broken answer may leave them out.
    names_threads: Arc<Mutex<bool>>,
    /// What a metadata call says: a thread, no thread, or an error.
    metadata: Arc<Mutex<&'static str>>,
    /// The address of the mail account.
    address: Arc<Mutex<&'static str>>,
}

impl RoomsMock {
    fn new() -> Self {
        Self {
            calls: Arc::default(),
            lists: Arc::default(),
            asked: Arc::default(),
            trap: Arc::default(),
            names_threads: Arc::new(Mutex::new(true)),
            metadata: Arc::new(Mutex::new("thread")),
            address: Arc::new(Mutex::new("rin@example.test")),
        }
    }

    /// The calls for messages since the last time this was asked.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// The calls for lists since the last time this was asked.
    fn take_lists(&self) -> Vec<String> {
        std::mem::take(&mut *self.lists.lock().unwrap())
    }

    /// How many calls since the last time this was asked had `room` in their path or query. A message id is no room.
    fn take_naming(&self, room: &str) -> usize {
        let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        std::mem::take(&mut *self.asked.lock().unwrap())
            .iter()
            .filter(|call| call.split(|c: char| !part(c)).any(|word| word == room))
            .count()
    }

    fn list(&self, call: String) {
        self.lists.lock().unwrap().push(call);
    }

    /// Runs `work` while the first call for messages waits for its answer.
    fn during_the_first(
        &self,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let (trap, trapped) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<()>>();
        *self.trap.lock().unwrap() = Some(trap);
        tokio::spawn(async move {
            let done = tokio::task::spawn_blocking(move || trapped.recv().unwrap())
                .await
                .unwrap();
            work.await;
            done.send(()).unwrap();
        })
    }

    fn content(&self, call: String) {
        self.calls.lock().unwrap().push(call);
        if let Some(trap) = self.trap.lock().unwrap().take() {
            let (done, wait) = std::sync::mpsc::channel();
            trap.send(done).unwrap();
            wait.recv().unwrap();
        }
    }
}

fn handle_rooms(
    State(state): State<RoomsMock>,
    _method: Method,
    uri: Uri,
    _headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let ask = |key: &str| query.get(key).map_or("", String::as_str);
    let path = uri.path();
    state
        .asked
        .lock()
        .unwrap()
        .push(format!("{path} {query:?}"));
    let data = match path {
        "/auth.test" => json!({"ok": true, "user_id": "U-RIN"}),
        "/users.conversations" => {
            state.list(path.to_owned());
            json!({"ok": true, "channels": [{"id": "out", "name": "out"}, {"id": "in", "name": "in"}]})
        }
        "/conversations.history" => {
            let (room, page) = (ask("channel"), ask("cursor"));
            state.content(format!(
                "{room} page {}",
                if page.is_empty() { "1" } else { page }
            ));
            let first = page.is_empty();
            json!({"ok": true, "has_more": first, "response_metadata": {"next_cursor": if first { "2" } else { "" }},
                "messages": [{"ts": if first { "1764586800.000200" } else { "1764586700.000100" }, "user": "U-KES",
                    "text": "Words."}]})
        }
        "/users/@me/guilds" => {
            state.list(path.to_owned());
            json!([{"id": "g", "name": "Guild"}])
        }
        "/guilds/g/channels" => {
            state.list(path.to_owned());
            json!([{"id": "out", "type": 0, "name": "out"}, {"id": "in", "type": 0, "name": "in"}])
        }
        "/channels/out/messages" | "/channels/in/messages" => {
            let room = path.split('/').nth(2).unwrap();
            state.content(format!("{room} page 1"));
            json!([{"id": format!("5-{room}"), "author": {"id": "u-1", "username": "mira"}, "content": "Words.",
                "timestamp": "2026-12-01T08:00:00+00:00"}])
        }
        "/gmail/v1/users/me/profile" => json!({"emailAddress": *state.address.lock().unwrap()}),
        "/gmail/v1/users/me/messages" if ask("labelIds") == "INBOX" => {
            state.list("mail INBOX".to_owned());
            let threads = *state.names_threads.lock().unwrap();
            let list = ["out", "in"].map(|room| {
                if threads {
                    json!({"id": format!("m-{room}"), "threadId": room})
                } else {
                    json!({"id": format!("m-{room}")})
                }
            });
            json!({"messages": list})
        }
        "/gmail/v1/users/me/messages" => {
            state.list(format!("mail {}", ask("labelIds")));
            json!({"resultSizeEstimate": 0})
        }
        _ => {
            let room = path.rsplit("m-").next().unwrap();
            state.content(format!("{room} {}", ask("format")));
            let says = *state.metadata.lock().unwrap();
            if ask("format") == "metadata" && says == "error" {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let mut mail = json!({"id": format!("m-{room}"), "threadId": room, "labelIds": ["INBOX"],
                "internalDate": "1764586800000", "payload": {"headers": [{"name": "From", "value": "mira@example.test"}]}});
            if ask("format") == "metadata" {
                assert!(!ask("fields").contains("snippet"));
                if says == "no thread" {
                    mail.as_object_mut().unwrap().remove("threadId");
                }
            } else {
                mail["payload"]["mimeType"] = json!("text/plain");
                mail["payload"]["body"] = json!({"data": URL_SAFE_NO_PAD.encode("Words.")});
            }
            mail
        }
    };
    axum::Json(data).into_response()
}

const ROOMS: [(&str, &str); 3] = [
    ("slack", "U-RIN"),
    ("discord", "u-rin"),
    ("mail", "rin@example.test"),
];

/// The list calls of a pass that starts from the beginning.
fn list_calls(channel: &str) -> &'static [&'static str] {
    match channel {
        "slack" => &["/users.conversations"],
        "discord" => &["/users/@me/guilds", "/guilds/g/channels"],
        _ => &["mail INBOX", "mail SENT"],
    }
}

struct Rooms {
    db: support::Database,
    store: Store,
    owners: OwnerStore,
    c: Client,
    vault: Vault,
    mock: RoomsMock,
    endpoints: Endpoints,
}

impl Rooms {
    async fn open(name: &str, channel: &str) -> Self {
        let db = support::database(name);
        let (s, owners, c) = (
            store(&db, 2).await,
            owner_store_for(&db).await,
            owner(&db).await,
        );
        let mut reader = json!({"item": "Reader"});
        if channel == "discord" {
            reader["account"] = json!("u-rin");
        }
        let settings = json!({"channels": {channel: true}, "channel_readers": {channel: reader}});
        assert!(matches!(
            apply_settings(&s, settings).await,
            SettingsWrite::Written { .. }
        ));
        let mock = RoomsMock::new();
        let base = start_mock(mock.clone(), handle_rooms).await;
        Self {
            db,
            store: s,
            owners,
            c,
            vault: vault_with(&[("Reader", "credential", "test-reader-value")]).await,
            mock,
            endpoints: Endpoints {
                discord: base.clone(),
                mail: base.clone(),
                slack: base,
                ..Endpoints::default()
            },
        }
    }

    async fn pass(&self, state: &mut ReaderState, budget: usize) -> Option<&'static str> {
        let (vault, now) = (Some(&self.vault), ts("2026-12-01T12:00:00Z"));
        let (s, owners, endpoints) = (&self.store, &self.owners, &self.endpoints);
        let passes =
            readers::run_once_with_budget(s, owners, vault, endpoints, state, budget, now).await;
        passes[0].error_code
    }

    /// The rooms that have messages.
    async fn stored(&self) -> Vec<String> {
        rows! { self.c, "SELECT DISTINCT r.key FROM channels.messages JOIN channels.rooms AS r USING (room_id) ORDER BY 1" }
    }
}

#[tokio::test]
async fn a_left_out_room_costs_no_call_in_a_fresh_a_resumed_or_an_older_queue() {
    for (channel, account) in ROOMS {
        for queue in ["fresh", "resumed", "older"] {
            let mut rooms = Rooms::open(&format!("left_out_{channel}_{queue}"), channel).await;
            let mut state = ReaderState::default();
            if queue != "fresh" {
                // The lists are read and the first room is queued, or its first page is read.
                let budget = 3;
                assert_eq!(rooms.pass(&mut state, budget).await, None);
                let mut saved = serde_json::to_value(&state).unwrap();
                if channel == "slack" {
                    assert!(saved["slack"]["pending_rooms"].get("out").is_some());
                }
                if channel == "mail" {
                    let pending = &mut saved["mail"]["drain"]["pending_ids"];
                    assert_eq!(
                        *pending,
                        json!([{"id": "m-out", "thread": "out"}, {"id": "m-in", "thread": "in"}])
                    );
                    if queue == "older" {
                        *pending = json!(["m-out", "m-in"]);
                    }
                }
                state = serde_json::from_value(saved).unwrap();
            }
            leave_out(&mut rooms.c, channel, account, "out").await;
            rooms.mock.take();
            rooms.mock.take_lists();
            rooms.mock.take_naming("out");
            assert_eq!(rooms.pass(&mut state, 20).await, None);
            // A mail queue that is resumed has its lists behind it.
            let lists: &[&str] = match (channel, queue) {
                ("mail", "resumed" | "older") => &[],
                _ => list_calls(channel),
            };
            assert_eq!(rooms.mock.take_lists(), lists, "{channel} {queue}");
            assert_eq!(rooms.mock.take_naming("out"), 0, "{channel} {queue}");
            let calls = rooms.mock.take();
            let expected: &[&str] = match (channel, queue) {
                ("slack", _) => &["in page 1", "in page 2"],
                ("discord", _) => &["in page 1"],
                (_, "older") => &["out metadata", "in metadata", "in full"],
                _ => &["in full"],
            };
            assert_eq!(calls, expected, "{channel} {queue}");
            let bodies = calls
                .iter()
                .filter(|c| c.starts_with("out") && !c.ends_with("metadata"));
            assert_eq!(bodies.count(), 0, "{channel} {queue}: {calls:?}");
            // Only a queue without threads has to ask which room a mail is in.
            let asked = calls.iter().any(|call| call == "out metadata");
            assert_eq!(
                asked,
                channel == "mail" && queue == "older",
                "{channel} {queue}: {calls:?}"
            );
            assert!(
                calls.iter().any(|c| c.starts_with("in ")),
                "{channel} {queue}: {calls:?}"
            );
            assert_eq!(rooms.stored().await, ["in"], "{channel} {queue}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_left_out_during_a_pass_is_not_read_again() {
    // Slack leaves its room out while page 1 is answered, and the others leave the second room out during the first.
    for (channel, account, room, expected) in [
        (
            "slack",
            "U-RIN",
            "out",
            vec!["out page 1", "in page 1", "in page 2"],
        ),
        ("discord", "u-rin", "in", vec!["out page 1"]),
        ("mail", "rin@example.test", "in", vec!["out full"]),
    ] {
        let rooms = Rooms::open(&format!("left_out_during_{channel}"), channel).await;
        let mut c = owner(&rooms.db).await;
        let during = rooms
            .mock
            .during_the_first(async move { leave_out(&mut c, channel, account, room).await });
        let mut state = ReaderState::default();
        assert_eq!(rooms.pass(&mut state, 20).await, None);
        during.await.unwrap();
        assert_eq!(rooms.mock.take(), expected, "{channel}");
        assert_eq!(rooms.mock.take_lists(), list_calls(channel), "{channel}");
        // Only the calls from before it was left out name the room.
        let before = expected.iter().filter(|call| call.starts_with(room));
        assert_eq!(rooms.mock.take_naming(room), before.count(), "{channel}");
        let left = if room == "out" { "in" } else { "out" };
        assert_eq!(rooms.stored().await, [left], "{channel}");
        assert!(
            serde_json::to_value(&state).unwrap()["slack"]["pending_rooms"]
                .get(room)
                .is_none()
        );
    }
}

/// An address that starts like a key is stored masked, and the provider knows it only as it is.
#[tokio::test]
async fn a_mail_account_whose_address_the_mask_changes_keeps_its_rooms_left_out() {
    let address = "sk-planning-team@example.test";
    let mut rooms = Rooms::open("left_out_masked_mail", "mail").await;
    *rooms.mock.address.lock().unwrap() = address;
    assert_eq!(rooms.pass(&mut ReaderState::default(), 20).await, None);
    assert_eq!(rooms.mock.take(), ["out full", "in full"]);
    let own = "SELECT key FROM channels.accounts WHERE read_since IS NOT NULL";
    let own = rooms.c.query_one(own, &[]).await.unwrap();
    assert_ne!(own.get::<_, String>(0), address);

    lina_core::channels::intake::leave_out(&mut rooms.c, "mail", address, "out")
        .await
        .unwrap();
    rooms.mock.take_lists();
    assert_eq!(rooms.pass(&mut ReaderState::default(), 20).await, None);
    assert_eq!(rooms.mock.take_lists(), list_calls("mail"));
    let calls = rooms.mock.take();
    assert!(!calls.iter().any(|c| c.starts_with("out")), "{calls:?}");
    assert_eq!(rooms.stored().await, ["in"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_eligibility_fetches_no_body() {
    let rooms = Rooms::open("left_out_unknown", "mail").await;
    *rooms.mock.names_threads.lock().unwrap() = false;
    for (says, error) in [("error", Some("http_error")), ("no thread", None)] {
        *rooms.mock.metadata.lock().unwrap() = says;
        let mut state = ReaderState::default();
        assert_eq!(rooms.pass(&mut state, 20).await, error, "{says}");
        let calls = rooms.mock.take();
        assert!(
            calls.iter().all(|call| call.ends_with("metadata")),
            "{says}: {calls:?}"
        );
        assert_eq!(rooms.mock.take_lists(), list_calls("mail"), "{says}");
        assert!(!calls.is_empty() && rooms.stored().await.is_empty());
    }
    // The store stops answering while the first body arrives, so nobody can say anything about the second room.
    for (channel, _) in ROOMS {
        let rooms = Rooms::open(&format!("left_out_unknown_store_{channel}"), channel).await;
        let c = owner(&rooms.db).await;
        let during = rooms.mock.during_the_first(async move {
            let gone = "ALTER TABLE channels.rooms RENAME COLUMN left_out TO moved";
            c.batch_execute(gone).await.unwrap();
        });
        let error = rooms.pass(&mut ReaderState::default(), 20).await;
        during.await.unwrap();
        assert_eq!(error, Some("store_error"), "{channel}");
        let first = if channel == "mail" {
            "out full"
        } else {
            "out page 1"
        };
        assert_eq!(rooms.mock.take(), [first], "{channel}");
        assert_eq!(rooms.mock.take_lists(), list_calls(channel), "{channel}");
    }
}
