use std::time::SystemTime;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use chrono::DateTime;
use lina_core::channels::readers::{self, Endpoints, ReaderState};
use lina_core::serve;
use lina_core::settings::SettingsWrite;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::process::{owner_coverage, test_core};
use super::{CAL, Provider, complete, configure, list, owner, patch_settings};
use crate::harness::{alpha_db, scratch, scripted_turns, until};

fn profile(address: &str) -> Response {
    Json(json!({"emailAddress":address})).into_response()
}

#[tokio::test]
async fn calendar_progress_requires_a_current_pass_and_an_uninterrupted_connection() {
    let db = alpha_db("reader_coverage");
    let model = scripted_turns(Vec::new());
    let home = scratch("reader-coverage");
    let path = home.join("channel-readers-state.json");
    let core = test_core(home, &model.base_url(), &db.app_dsn(), &db.owner_dsn()).await;
    let store = core.store.clone();
    let os = core.owner_store.clone();
    let vault = core.secrets.clone();
    let c = owner(&db).await;
    let calendar = Provider::start(vec![
        complete(json!([]), "private-page"),
        StatusCode::SERVICE_UNAVAILABLE.into_response(),
        complete(json!([]), "second"),
        complete(json!([]), "same-time"),
        complete(json!([]), "earlier-time"),
        complete(json!([]), "verified"),
    ])
    .await;
    let mut endpoints = Endpoints {
        calendar: calendar.base.clone(),
        ..Default::default()
    };
    assert!(matches!(
        configure(&store, json!({"item":"Calendar","account":CAL})).await,
        SettingsWrite::Written { .. }
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/lina", listener.local_addr().unwrap());
    let server = tokio::spawn(serve::serve_with_readers(listener, core, endpoints.clone()));
    let mut state = until("initial read", || async {
        let loaded = ReaderState::load(&path);
        loaded.calendar.coverage(CAL).map(|_| loaded)
    })
    .await;
    let initial = owner_coverage(&api).await;
    assert_eq!(initial["calendar"]["status"], "read");
    let start = initial["calendar"]["last_success"]
        .as_str()
        .unwrap()
        .parse::<DateTime<chrono::Utc>>()
        .unwrap();
    let raw = std::fs::read(&path).unwrap();
    let mut legacy: Value = serde_json::from_slice(&raw).unwrap();
    legacy.as_object_mut().unwrap().remove("calendar_check");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(
        owner_coverage(&api).await["calendar"],
        json!({"status":"unknown"})
    );
    std::fs::write(&path, raw).unwrap();
    let failed = readers::run_once(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        SystemTime::now().into(),
    )
    .await;
    assert_eq!(failed[0].error_code, Some("http_error"));
    let mut expected = initial.clone();
    expected["calendar"]["status"] = json!("failed");
    assert_eq!(owner_coverage(&api).await, expected);
    let restored_at = DateTime::<chrono::Utc>::from(SystemTime::now());
    let recovered = readers::run_once(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        restored_at,
    )
    .await;
    assert_eq!(recovered[0].error_code, None);
    assert_eq!(
        owner_coverage(&api).await["calendar"],
        json!({"status":"unknown"})
    );
    state.save(&path).unwrap();
    assert_eq!(owner_coverage(&api).await["calendar"]["status"], "read");
    for when in [restored_at, start] {
        readers::run_once(&store, &os, vault.as_deref(), &endpoints, &mut state, when).await;
        state.save(&path).unwrap();
        assert_eq!(
            owner_coverage(&api).await["calendar"],
            json!({"status":"unknown"})
        );
    }
    readers::run_once(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        SystemTime::now().into(),
    )
    .await;
    state.save(&path).unwrap();
    assert_eq!(owner_coverage(&api).await["calendar"]["status"], "read");
    c.execute(
        "UPDATE channels.passes SET good_at=good_at+interval '1 year' WHERE channel='calendar'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        owner_coverage(&api).await["calendar"],
        json!({"status":"unknown"})
    );
    assert!(start <= DateTime::<chrono::Utc>::from(SystemTime::now()));
    let release = std::sync::Arc::new(Notify::new());
    let waiting = std::sync::Arc::new(Notify::new());
    let app = Router::new().fallback({
        let release = release.clone();
        let waiting = waiting.clone();
        move || {
            let release = release.clone();
            let waiting = waiting.clone();
            async move {
                waiting.notify_one();
                release.notified().await;
                complete(json!([]), "late")
            }
        }
    });
    endpoints.calendar = format!("http://{}", crate::harness::serve(app).await);
    c.execute(
        "UPDATE channels.passes SET good_at=good_at-interval '1 year' WHERE channel='calendar'",
        &[],
    )
    .await
    .unwrap();
    let pending = readers::run_once(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        SystemTime::now().into(),
    );
    let replace = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), waiting.notified())
            .await
            .unwrap();
        for account in ["other@example.test", CAL] {
            assert!(matches!(
                configure(&store, json!({"item":"Calendar","account":account})).await,
                SettingsWrite::Written { .. }
            ));
        }
        release.notify_one();
    };
    let (late, ()) = tokio::join!(pending, replace);
    assert_eq!(late[0].error_code, None);
    state.save(&path).unwrap();
    assert_eq!(
        owner_coverage(&api).await,
        json!({"calendar":{"status":"unknown"}})
    );
    assert!(matches!(
        patch_settings(&store, json!({"channels":{"calendar":false}})).await,
        SettingsWrite::Written { .. }
    ));
    assert_eq!(owner_coverage(&api).await, json!({}));
    server.abort();
}

#[tokio::test]
async fn expired_calendar_history_and_mail_progress_stay_independent() {
    let db = alpha_db("calendar_mail");
    let model = scripted_turns(Vec::new());
    let home = scratch("two-readers");
    let path = home.join("channel-readers-state.json");
    let core = test_core(home, &model.base_url(), &db.app_dsn(), &db.owner_dsn()).await;
    let store = core.store.clone();
    let os = core.owner_store.clone();
    let vault = core.secrets.clone();
    let address = "synthetic-a@example.test";
    let empty = || Json(json!({"messages":[]})).into_response();
    let mail = Provider::start(vec![
        profile(address),
        empty(),
        empty(),
        profile(address),
        empty(),
        profile("other@example.test"),
    ])
    .await;
    let calendar = Provider::start(vec![
        complete(json!([]), "private-page"),
        StatusCode::GONE.into_response(),
        list(json!([]), "nextPageToken", "new-page"),
        complete(json!([]), "recovered"),
    ])
    .await;
    let endpoints = Endpoints {
        mail: mail.base.clone(),
        calendar: calendar.base.clone(),
        ..Default::default()
    };
    let patch = json!({"channels":{"mail":true,"calendar":true},"channel_readers":{"mail":{"item":"Calendar"},"calendar":{"item":"Calendar","account":CAL}}});
    assert!(matches!(
        patch_settings(&store, patch).await,
        SettingsWrite::Written { .. }
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/lina", listener.local_addr().unwrap());
    let server = tokio::spawn(serve::serve_with_readers(listener, core, endpoints.clone()));
    let mut state = until("first calendar and mail pass", || async {
        let loaded = ReaderState::load(&path);
        loaded.calendar.coverage(CAL).map(|_| loaded)
    })
    .await;
    let initial = owner_coverage(&api).await;
    for name in ["mail", "calendar"] {
        assert_eq!(initial[name]["status"], "read");
        assert_eq!(initial[name]["last_pass_items"], 0);
        assert_eq!(initial[name]["in_progress"], false);
        assert_eq!(initial[name]["last_gap"], Value::Null);
    }
    let rescan = DateTime::<chrono::Utc>::from(SystemTime::now());
    let reports = readers::run_once_with_budget(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        2,
        rescan,
    )
    .await;
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|p| p.error_code.is_none()));
    state.save(&path).unwrap();
    let pending = owner_coverage(&api).await;
    for name in ["mail", "calendar"] {
        assert_eq!(pending[name]["in_progress"], true);
        assert_eq!(
            pending[name]["completed_through"],
            initial[name]["completed_through"]
        );
        assert_eq!(pending[name]["last_gap"], Value::Null);
    }
    assert!(!pending.to_string().contains("new-page"));
    readers::run_once(
        &store,
        &os,
        vault.as_deref(),
        &endpoints,
        &mut state,
        SystemTime::now().into(),
    )
    .await;
    state.save(&path).unwrap();
    let result = owner_coverage(&api).await;
    assert_eq!(result["mail"], json!({"status":"failed"}));
    assert_eq!(result["calendar"]["status"], "read");
    assert_eq!(result["calendar"]["in_progress"], false);
    assert_eq!(result["calendar"]["completed_through"], rescan.timestamp());
    assert_eq!(
        result["calendar"]["last_gap"],
        json!({"kind":"unknown_history","after":initial["calendar"]["completed_through"],"before":rescan.timestamp()})
    );
    assert!(!result.to_string().contains("example.test"));
    assert!(!result.to_string().contains("recovered"));
    assert_eq!(mail.calls.lock().unwrap().len(), 6);
    calendar.check(&[
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&syncToken=private-page",
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&pageToken=new-page",
    ]);
    server.abort();
}
