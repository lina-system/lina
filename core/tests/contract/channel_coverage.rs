use crate::{TOKEN, client, magpie::Magpie, send, server, setup_store, url};
use serde_json::{Value, json};

const PATH: &str = "/channels/coverage";

async fn coverage(endpoint: &str) -> Value {
    let request = |address| {
        client()
            .get(endpoint)
            .header("X-Lina-Token", TOKEN)
            .header("X-Forwarded-For", address)
    };
    let response = send(request(server::OWNER_ADDRESS)).await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.headers["cache-control"], "no-store");
    let outsider = send(request(server::OTHER_ADDRESS)).await;
    assert_eq!(outsider.status, 403);
    assert!(!outsider.body.contains("mail"));
    assert_eq!(send(client().get(endpoint)).await.status, 401);
    response
        .conforms("platform", "GET /channels/coverage")
        .json()["channels"]
        .take()
}

#[tokio::test]
async fn only_the_owner_can_distinguish_an_absent_reader_from_an_uncollected_one() {
    let (db, store) = setup_store("absent_reader").await;
    let model = Magpie::start(vec![]);
    let home = home();
    let args = server::owner_args(&home);
    let core = server::Core::start_with_args(
        &db,
        &model,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let endpoint = url(&core, PATH);
    assert_eq!(coverage(&endpoint).await, json!({}));
    configure(&store, true).await;
    assert_eq!(
        coverage(&endpoint).await,
        json!({"mail":{"status":"uncollected"}})
    );
    configure(&store, false).await;
    assert_eq!(coverage(&endpoint).await, json!({}));
}

fn home() -> std::path::PathBuf {
    let dir =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn configure(store: &lina_core::store::Store, enabled: bool) {
    use lina_core::settings::{SettingsEdit, SettingsWrite, settings_revision, settings_write};
    let patch =
        json!({"channels":{"mail":enabled},"channel_readers":{"mail":{"item":"Mail Reader"}}});
    let result = store
        .shared(async |tx| {
            let etag = settings_revision(tx, None).await?.unwrap().etag();
            settings_write(
                tx,
                &etag,
                SettingsEdit::Patch(&patch),
                &json!({"kind":"owner"}),
                false,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(result, SettingsWrite::Written { .. }));
}

#[tokio::test]
async fn progress_requires_a_matching_mail_read_on_this_server() {
    use axum::{Json, Router, http::StatusCode, response::IntoResponse};
    use lina_core::{
        channels::readers::{self, Endpoints, ReaderState},
        permissions::secrets::{Field, Secret, Secrets as _, StandIn, Vault},
        serve,
        store::OwnerStore,
    };
    use std::{
        sync::Arc,
        time::{Duration, SystemTime},
    };
    use tokio::{net::TcpListener, sync::Mutex, time::timeout};

    let (db, store) = setup_store("mail_coverage").await;
    configure(&store, true).await;
    let owner = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let model = Magpie::start(vec![]);
    let dir = home();
    let path = dir.join("channel-readers-state.json");
    let args = server::owner_args(&dir);
    let items = StandIn::default();
    items
        .add(
            "Mail Reader",
            vec![Field {
                label: "credential".into(),
                value: Secret::from("synthetic-read-only-value".to_owned()),
                concealed: true,
            }],
        )
        .await
        .unwrap();
    let vault = Arc::new(Vault::StandIn {
        name: "tests".into(),
        items,
    });
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let replies = Arc::new(Mutex::new(rx));
    let provider = Router::new().fallback(move || {
        let replies = replies.clone();
        async move { replies.lock().await.recv().await.unwrap() }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoints = Endpoints {
        mail: format!("http://{}", listener.local_addr().unwrap()),
        ..Default::default()
    };
    tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let launch = async || {
        let core = serve::Core {
            app: None,
            cors: None,
            engine: server::engine(),
            engine_limit: serve::DEFAULT_ENGINE_LIMIT,
            forge: None,
            forge_sync: None,
            goal_driver: false,
            hold: Duration::from_secs(1800),
            large_files: lina_core::large_files::LargeFiles::built_in(dir.join("large-files")),
            home: dir.clone(),
            lease: Duration::from_secs(90),
            model: lina_core::model::Magpie::new(&model.base_url(), server::KEY).unwrap(),
            owner: serve::Owner::new(args[1].clone(), vec![args[3].clone()], args[5].clone())
                .unwrap()
                .with_local_proxy(args[7].parse().unwrap()),
            owner_store: owner.clone(),
            secrets: Some(vault.clone()),
            spool: None,
            stall: lina_core::goals::STALL,
            store: store.clone(),
            preview_life: Duration::from_secs(1800),
            public_url: None,
            screen_summaries: None,
            ticket_life: Duration::from_secs(30),
            tool_limit: Duration::from_secs(60),
            token: TOKEN.into(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/lina{PATH}", listener.local_addr().unwrap());
        let task = tokio::spawn(serve::serve_with_readers(listener, core, endpoints.clone()));
        (endpoint, task)
    };
    let profile = |name: &str| Json(json!({"emailAddress":name})).into_response();
    let account = "reader@example.test";
    let empty = || Json(json!({"messages":[]})).into_response();
    for reply in [profile(account), empty(), empty()] {
        tx.send(reply).await.unwrap();
    }
    let (endpoint, server) = launch().await;
    timeout(crate::WAIT, async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let initial = coverage(&endpoint).await;
    let mail = &initial["mail"];
    assert_eq!(mail["status"], "read");
    assert_eq!(mail["last_pass_items"], 0);
    assert_eq!(mail["in_progress"], false);
    assert!(mail["completed_through"].is_i64());
    assert_eq!(mail["last_gap"], Value::Null);
    assert!(!initial.to_string().contains("example.test"));

    let mut state = ReaderState::load(&path);
    let pass = async |state: &mut ReaderState, budget, now| {
        let reports = readers::run_once_with_budget(
            &store,
            &owner,
            Some(&vault),
            &endpoints,
            state,
            budget,
            now,
        )
        .await;
        assert_eq!(reports.len(), 1);
        reports[0].error_code
    };
    let now = || chrono::DateTime::from(SystemTime::now());
    tx.send(profile(account)).await.unwrap();
    tx.send(Json(json!({"messages":[{"id":"pending-id"}]})).into_response())
        .await
        .unwrap();
    let at = now();
    assert_eq!(pass(&mut state, 2, at).await, None);
    let unknown = json!({"mail":{"status":"unknown"}});
    assert_eq!(coverage(&endpoint).await, unknown);
    state.save(&path).unwrap();
    let partial = coverage(&endpoint).await;
    assert_eq!(partial["mail"]["in_progress"], true);
    assert_eq!(
        partial["mail"]["completed_through"],
        mail["completed_through"]
    );
    assert!(!partial.to_string().contains("pending-id"));
    for other in ["changed@example.test", ""] {
        tx.send(profile(other)).await.unwrap();
        assert!(pass(&mut state, 3, now()).await.is_some());
        assert_eq!(
            coverage(&endpoint).await,
            json!({"mail":{"status":"failed"}})
        );
    }
    for reply in [
        profile(account),
        empty(),
        StatusCode::NOT_FOUND.into_response(),
    ] {
        tx.send(reply).await.unwrap();
    }
    assert_eq!(pass(&mut state, 3, now()).await, None);
    state.save(&path).unwrap();
    let recovered = coverage(&endpoint).await;
    assert_eq!(
        recovered["mail"]["last_gap"],
        json!({"kind":"unavailable","count":1,"after":mail["completed_through"],"before":at.timestamp()})
    );
    assert_eq!(recovered["mail"]["in_progress"], false);
    configure(&store, false).await;
    configure(&store, true).await;
    assert_eq!(coverage(&endpoint).await, unknown);
    for reply in [profile(account), empty(), empty()] {
        tx.send(reply).await.unwrap();
    }
    assert_eq!(pass(&mut state, 3, now()).await, None);
    state.save(&path).unwrap();
    assert_eq!(coverage(&endpoint).await["mail"]["status"], "read");
    server.abort();
    let (restarted, server) = launch().await;
    assert_eq!(coverage(&restarted).await, unknown);
    server.abort();
}
