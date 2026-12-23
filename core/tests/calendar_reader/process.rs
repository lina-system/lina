use std::env;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::response::IntoResponse;
use lina_core::memory::readers::{Endpoints, ReaderState};
use lina_core::serve;
use lina_core::store::{OwnerStore, Store};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::{CAL, Provider, TOKEN, complete, configure, event, owner, vault};
use crate::harness::{self, call1, done, parsed, say, says, until};
use crate::magpie::Magpie;
use crate::{server, support::Database};

const CHILD: &str = "LINA_TEST_CALENDAR_HOME";
const OTHER: &str = "other@example.test";

pub(super) async fn test_core(home: PathBuf, model: &str, app: &str, owner: &str) -> serve::Core {
    let args = server::owner_args(&home);
    serve::Core {
        app: None,
        cors: None,
        engine: server::engine(),
        engine_limit: serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        large_files: lina_core::large_files::LargeFiles::built_in(home.join("large-files")),
        home,
        lease: Duration::from_secs(90),
        model: lina_core::model::Magpie::new(model, server::KEY).unwrap(),
        owner: serve::Owner::new(args[1].clone(), vec![args[3].clone()], args[5].clone())
            .unwrap()
            .with_local_proxy(args[7].parse().unwrap()),
        owner_store: OwnerStore::connect(owner.parse().unwrap(), 2)
            .await
            .unwrap(),
        secrets: Some(Arc::new(vault().await)),
        spool: None,
        stall: lina_core::goals::STALL,
        store: Store::connect(app, 8).await.unwrap(),
        preview_life: Duration::from_secs(1800),
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: server::TOKEN.into(),
    }
}

async fn serve_child(home: PathBuf) {
    let core = test_core(
        home,
        &env::var("CALENDAR_MODEL").unwrap(),
        &env::var("CALENDAR_APP").unwrap(),
        &env::var("CALENDAR_OWNER").unwrap(),
    )
    .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    println!(
        "\nlina-core: listening on {}",
        listener.local_addr().unwrap()
    );
    let endpoints = Endpoints {
        calendar: env::var("CALENDAR_PROVIDER").unwrap(),
        ..Default::default()
    };
    serve::serve_with_readers(listener, core, endpoints)
        .await
        .unwrap();
}

fn launch(db: &Database, home: &Path, provider: &Provider, model: &Magpie) -> server::Core {
    let mut child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "process::scheduled_reads_survive_process_restart",
            "--nocapture",
        ])
        .env(CHILD, home)
        .env("CALENDAR_OWNER", db.owner_dsn())
        .env("CALENDAR_APP", db.app_dsn())
        .env("CALENDAR_PROVIDER", &provider.base)
        .env("CALENDAR_MODEL", model.base_url())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    for line in stdout.lines().map_while(Result::ok) {
        if line.starts_with("lina-core: listening on ") {
            return server::Core::listening(child, &line);
        }
    }
    panic!("calendar server exited before binding: {:?}", child.wait());
}

async fn coverage(core: &server::Core) -> Value {
    owner_coverage(&harness::api(core)).await
}

pub(super) async fn owner_coverage(api: &str) -> Value {
    let url = format!("{api}/channels/coverage");
    let client = harness::client();
    let read = |address| {
        client
            .get(&url)
            .header("X-Lina-Token", server::TOKEN)
            .header("X-Forwarded-For", address)
    };
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    let outsider = read(server::OTHER_ADDRESS).send().await.unwrap();
    assert_eq!(outsider.status(), 403);
    let error = outsider.text().await.unwrap();
    assert!(!error.contains("calendar") && !error.contains("mail"));
    let response = read(server::OWNER_ADDRESS)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let text = response.text().await.unwrap();
    for hidden in [
        TOKEN,
        CAL,
        OTHER,
        "after-recovery",
        "after-replay",
        "other-calendar",
        "shared1",
        "private-page",
        "process",
        "revision",
    ] {
        assert!(!text.contains(hidden));
    }
    serde_json::from_str::<Value>(&text).unwrap()["channels"].take()
}

async fn select_calendar(core: &server::Core, account: &str) {
    let url = format!("{}/settings", harness::api(core));
    let client = harness::client();
    let request = |method| {
        client
            .request(method, &url)
            .header("X-Lina-Token", server::TOKEN)
            .header("X-Forwarded-For", server::OWNER_ADDRESS)
    };
    let current = request(reqwest::Method::GET)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let patched = request(reqwest::Method::PATCH)
        .header("If-Match", &current.headers()["etag"])
        .json(&json!({"channel_readers":{"calendar":{"account":account}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), 200);
}

fn search_result_ref(result: &Value) -> &str {
    result["external"]
        .as_str()
        .unwrap()
        .split_once("source: ")
        .unwrap()
        .1
        .split_once(" |")
        .unwrap()
        .0
}

fn calendar_model() -> Magpie {
    let mut turn = 0;
    Magpie::answering_with_background(harness::source_facts, move |req| {
        turn += 1;
        match turn {
            1 => call1(
                "zone_search",
                "search",
                json!({"channel":"calendar","query":"America/New_York"}),
            ),
            2 => {
                let result = harness::result_of(&req.body, "zone_search");
                call1(
                    "zone_open",
                    "open",
                    json!({"ref":search_result_ref(&result)}),
                )
            }
            _ => says("Checked."),
        }
    })
}

#[tokio::test]
async fn scheduled_reads_survive_process_restart() {
    if let Some(home) = env::var_os(CHILD) {
        return serve_child(home.into()).await;
    }
    let db = harness::alpha_db("calendar_server");
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let c = owner(&db).await;
    let home = harness::scratch("calendar-core");
    let path = home.join("channel-readers-state.json");
    assert!(matches!(
        configure(&store, json!({"account":CAL,"item":"Calendar"})).await,
        lina_core::settings::SettingsWrite::Written { .. }
    ));
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let edited = event("shared1", "Quince");
    let release = Arc::new(tokio::sync::Notify::new());
    let paused = Arc::clone(&release);
    let invalid = axum::body::Body::from_stream(futures_util::stream::once(async move {
        paused.notified().await;
        Ok::<_, std::io::Error>(r#"{"kind":"calendar#calendar"}"#)
    }));
    let provider = Provider::start(vec![
        complete(json!([]), "empty"),
        invalid.into_response(),
        complete(json!([edited]), "after-recovery"),
        complete(json!([edited]), "after-replay"),
        complete(json!([event("shared1", "Other")]), "other-calendar"),
    ])
    .await;
    let mut previous = ReaderState::default();
    let mut good: Option<SystemTime> = None;
    let mut empty = None;
    let mut stored = None;
    for pass in 0..5 {
        let id = format!("empty_{pass}");
        let model = if pass == 3 {
            calendar_model()
        } else {
            harness::scripted_turns(vec![
                call1(
                    &id,
                    "search",
                    json!({"channel":"calendar","query":"America/New_York"}),
                ),
                says("Checked."),
            ])
        };
        let mut core = launch(&db, &home, &provider, &model);
        let account = if pass == 4 { OTHER } else { CAL };
        if pass == 1 {
            assert_eq!(
                coverage(&core).await["calendar"],
                json!({"status":"unknown"})
            );
            release.notify_one();
        }
        let (read_at, state) = until("calendar pass and saved cursor", || async {
            let row = c.query_opt("SELECT good_at, good_messages, failed_at > good_at AS failed, failed_code FROM memory.channel_passes WHERE channel='calendar' AND node='core'",&[]).await.unwrap()?;
            let at = row.get::<_,SystemTime>(0);
            let state = ReaderState::load(&path);
            if pass == 1 {
                if row.get::<_,Option<bool>>(2) != Some(true) { return None; }
                assert_eq!(row.get::<_,String>(3),"bad_response");
                assert_eq!(Some(at),good);
                assert_eq!(state,previous);
            } else if Some(at) <= good || state == previous { return None; }
            assert_eq!(row.get::<_,i32>(1),i32::from(pass >= 2));
            assert!(state.calendar.coverage(account).unwrap().through.is_some());
            Some((at,state))
        }).await;
        good = Some(read_at);
        previous = state;
        let settings = harness::get_json(&core, "/settings").await;
        assert_eq!(
            settings["settings"]["channel_readers"]["calendar"]["account"],
            account
        );
        assert!(!settings.to_string().contains(TOKEN));
        assert!(!std::fs::read_to_string(&path).unwrap().contains(TOKEN));
        let channels = coverage(&core).await;
        assert!(channels.get("mail").is_none());
        let current = &channels["calendar"];
        if pass == 1 {
            assert_eq!(current, &json!({"status":"failed"}));
        } else {
            assert_eq!(current["status"], "read", "{current}");
            assert_eq!(current["last_pass_items"], i32::from(pass >= 2));
            assert_eq!(
                current["completed_through"],
                previous
                    .calendar
                    .coverage(account)
                    .unwrap()
                    .through
                    .unwrap()
            );
            assert_eq!(current["in_progress"], false);
        }
        if pass < 2 {
            done(&say(&core, "Check the calendar.").await);
            let answer = parsed(&model, &id);
            assert_eq!(answer["hits"], json!([]));
            if let Some(first) = empty {
                println!(
                    "calendar empty after a successful list: {first}; after a failed read: {answer}"
                );
            }
            empty = Some(answer);
        }
        if pass == 2 || pass == 3 {
            let row = c
                .query_one(
                    "SELECT 'chan:' || message_id FROM memory.channel_messages",
                    &[],
                )
                .await
                .unwrap();
            let reference = row.get::<_, String>(0);
            if pass == 3 {
                assert_eq!(stored.as_ref(), Some(&reference));
                done(&say(&core, "Look up the original time zone.").await);
                let search = parsed(&model, "zone_search");
                let open = parsed(&model, "zone_open");
                assert_eq!(search_result_ref(&search), reference);
                assert_eq!(open["ref"], reference);
                assert_eq!(open["grade"], "external");
                for result in [search, open] {
                    let quoted = result["external"].as_str().unwrap();
                    for part in [
                        "<external-data>",
                        "from: calendar:",
                        "America/New_York",
                        "Asia/Seoul",
                        "Quince",
                        "</external-data>",
                    ] {
                        assert!(quoted.contains(part));
                    }
                    assert!(!quoted.contains("synthetic-hidden"));
                }
                for id in [OTHER, CAL, OTHER] {
                    select_calendar(&core, id).await;
                    assert_eq!(
                        coverage(&core).await["calendar"],
                        json!({"status":"unknown"})
                    );
                }
            }
            stored = Some(reference);
        }
        if pass == 4 {
            let rows: i64 =
                harness::db_cnt(&db, "memory.channel_messages WHERE key='shared1'").await;
            assert_eq!(rows, 2);
            db.lina_core(&["keep", "channels", "leave-out", "calendar", OTHER, OTHER]);
            assert_eq!(coverage(&core).await, json!({}));
        }
        core.terminate();
    }
    assert_eq!(previous.calendar.coverage(CAL), None);
    let count: i64 = c
        .query_one(
            "SELECT count(*) FROM memory.channel_messages WHERE key='shared1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    for ((method, uri, auth), (account, suffix)) in calls.iter().zip([
        (CAL, ""),
        (CAL, "&syncToken=empty"),
        (CAL, "&syncToken=empty"),
        (CAL, "&syncToken=after-recovery"),
        (OTHER, ""),
    ]) {
        assert_eq!(*method, reqwest::Method::GET);
        assert!(*auth);
        assert_eq!(
            uri.to_string(),
            format!(
                "/calendar/v3/calendars/{account}/events?maxResults=100&showDeleted=true{suffix}"
            )
        );
    }
}

#[tokio::test]
async fn absent_and_excluded_calendars_give_the_same_empty_result_and_denial() {
    let db = harness::alpha_db("calendar_visibility");
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let mut c = owner(&db).await;
    let home = harness::scratch("calendar-visibility");
    let provider = Provider::start(vec![complete(
        json!([event("secret1", "Quince")]),
        "private-page",
    )])
    .await;
    let args = json!({"channel":"calendar", "query":"Quince"});
    let model = harness::scripted_turns(vec![
        call1("absent", "search", args.clone()),
        says("Checked."),
        call1("excluded", "search", args),
        says("Checked."),
    ]);
    let mut core = launch(&db, &home, &provider, &model);
    let denied = async || {
        let response = harness::client()
            .get(format!("{}/channels/coverage", harness::api(&core)))
            .header("X-Lina-Token", server::TOKEN)
            .header("X-Forwarded-For", server::OTHER_ADDRESS)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        let mut headers = response.headers().clone();
        headers.remove("date");
        (headers, response.text().await.unwrap())
    };
    let before = denied().await;
    assert_eq!(coverage(&core).await, json!({}));
    let prompt = "Find Quince in the calendar.";
    done(&say(&core, prompt).await);
    let absent = parsed(&model, "absent");
    assert_eq!(absent, json!({"hits":[]}));
    assert_eq!(
        super::collect(&provider, &mut c, &mut ReaderState::default(), 1, 0).await,
        Ok(1)
    );
    db.lina_core(&["keep", "channels", "leave-out", "calendar", CAL, CAL]);
    assert!(matches!(
        configure(&store, json!({"account":CAL,"item":"Calendar"})).await,
        lina_core::settings::SettingsWrite::Written { .. }
    ));
    assert_eq!(coverage(&core).await, json!({}));
    assert_eq!(denied().await, before);
    done(&say(&core, prompt).await);
    let excluded = parsed(&model, "excluded");
    assert_eq!(excluded, absent);
    provider.check(&["maxResults=100&showDeleted=true"]);
    core.terminate();
}

#[tokio::test]
async fn expiry_on_the_last_call_starts_a_fresh_scan_after_restart() {
    use axum::http::StatusCode;
    use lina_core::memory::readers::MAX_CALLS_PER_PASS;

    let db = harness::alpha_db("calendar_last_call");
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let c = owner(&db).await;
    let home = harness::scratch("calendar-last-call");
    let path = home.join("channel-readers-state.json");
    assert!(matches!(
        configure(&store, json!({"account":CAL,"item":"Calendar"})).await,
        lina_core::settings::SettingsWrite::Written { .. }
    ));
    let model = harness::scripted_turns(vec![]);
    let rows = async || {
        c.query("SELECT text FROM memory.channel_messages ORDER BY key", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<_, String>(0))
            .collect::<Vec<_>>()
    };
    let page = |n: usize, items| super::list(items, "nextPageToken", &format!("step-{n}"));
    let first = complete(
        json!([
            event("a", "Early"),
            event("b", "Late"),
            event("c", "Missing")
        ]),
        "initial",
    );
    let mut expiring: Vec<_> = (1..50).map(|n| page(n, json!([]))).collect();
    expiring.push(StatusCode::GONE.into_response());
    let mut replacement = vec![page(1, json!([event("a", "Refreshed")]))];
    replacement.extend((2..=50).map(|n| page(n, json!([]))));
    let last = complete(json!([event("b", "Returned")]), "replacement");
    let release = Arc::new(tokio::sync::Notify::new());
    let paused = release.clone();
    let recheck = axum::body::Body::from_stream(futures_util::stream::once(async move {
        paused.notified().await;
        Ok::<_, std::io::Error>(
            r#"{"kind":"calendar#events","timeZone":"UTC","items":[],"nextSyncToken":"checked"}"#,
        )
    }))
    .into_response();
    let mut prior = ReaderState::default();
    let mut through = None;
    let mut started = None;
    let mut gap = Value::Null;
    let mut observations = Vec::new();
    for (pass, replies) in [
        vec![first],
        expiring,
        replacement,
        vec![last],
        vec![recheck],
    ]
    .into_iter()
    .enumerate()
    {
        let provider = Provider::start(replies).await;
        let mut core = launch(&db, &home, &provider, &model);
        until("first calendar request", || async {
            (!provider.calls.lock().unwrap().is_empty()).then_some(())
        })
        .await;
        let (sync, continuation) = {
            let calls = provider.calls.lock().unwrap();
            let query = calls[0].1.query().unwrap();
            (query.contains("syncToken="), query.contains("pageToken="))
        };
        println!(
            "calendar pass={pass} pid={} first_sync={sync} first_page={continuation}",
            core.pid()
        );
        assert_eq!(
            (sync, continuation),
            [
                (false, false),
                (true, false),
                (false, false),
                (false, true),
                (true, false)
            ][pass]
        );
        if pass == 4 {
            assert!(ReaderState::load(&path) == prior);
            assert_eq!(
                coverage(&core).await,
                json!({"calendar":{"status":"unknown"}})
            );
            assert_eq!(rows().await[2], "unavailable");
            println!("calendar restart before recheck: saved progress retained, owner unknown");
            release.notify_one();
        }
        let state = until("saved calendar progress or rejected pass", || async {
            let current = ReaderState::load(&path);
            let failed = c.query_opt(
                "SELECT FROM memory.channel_passes WHERE channel='calendar' AND node='core' AND failed_at > good_at",
                &[],
            ).await.unwrap().is_some();
            (current != prior || failed).then_some(current)
        }).await;
        let count = {
            let calls = provider.calls.lock().unwrap();
            assert!(
                calls
                    .iter()
                    .all(|(method, _, auth)| method == axum::http::Method::GET && *auth)
            );
            if pass == 1 || pass == 2 {
                for (n, (_, uri, _)) in calls.iter().enumerate() {
                    let query = uri.query().unwrap();
                    assert_eq!(query.contains("syncToken="), pass == 1);
                    assert_eq!(query.contains("pageToken="), n != 0);
                }
            }
            if pass == 3 {
                assert!(calls[0].1.query().unwrap().contains("pageToken=step-50"));
            }
            if pass == 4 {
                assert!(
                    calls[0]
                        .1
                        .query()
                        .unwrap()
                        .contains("syncToken=replacement")
                );
            }
            calls.len()
        };
        assert!(count <= MAX_CALLS_PER_PASS);
        assert_eq!(count, [1, 50, 50, 1, 1][pass]);
        let progress = state.calendar.coverage(CAL).unwrap();
        let view = coverage(&core).await;
        let status = &view["calendar"];
        let events = rows().await;
        assert_eq!(events.len(), 3);
        println!(
            "calendar pass={pass} calls={count} owner={} through={:?} active={} gap={} unavailable={}",
            status["status"],
            progress.through,
            progress.in_progress_since.is_some(),
            progress.last_gap.is_some(),
            events.iter().filter(|t| *t == "unavailable").count()
        );
        core.terminate();
        if pass == 0 {
            through = progress.through;
            assert!(through.is_some());
        }
        if pass < 3 {
            assert_eq!(progress.through, through);
            assert!(progress.last_gap.is_none());
            assert!(events[1].contains("Late") && events[2].contains("Missing"));
        }
        if pass == 2 {
            assert!(events[0].contains("Refreshed"));
            started = progress.in_progress_since;
            assert!(started > through);
        }
        if pass >= 3 {
            assert!(events[0].contains("Refreshed") && events[1].contains("Returned"));
            assert_eq!(events[2], "unavailable");
            if pass == 3 {
                assert_eq!(progress.through, started);
                gap = json!({"kind":"unknown_history","after":through,"before":started});
            }
        }
        observations.push((status.clone(), progress, gap.clone()));
        prior = state;
        if pass == 0 {
            until("later scan boundary", || async {
                (chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).timestamp()
                    > through.unwrap())
                .then_some(())
            })
            .await;
        }
    }
    for (pass, (status, progress, gap)) in observations.iter().enumerate() {
        assert_eq!(status["status"], "read");
        assert_eq!(status["completed_through"], json!(progress.through));
        assert_eq!(status["in_progress"], pass == 1 || pass == 2);
        assert_eq!(status["last_gap"], *gap);
    }
}
