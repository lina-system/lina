#[allow(dead_code)]
mod support;

use axum::{
    Json, Router,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use lina_core::memory::{
    keep::channels::{ingest, leave_out},
    readers::{
        ReaderState,
        calendar::{self, Coverage, Gap},
    },
};
use lina_core::permissions::secrets::Secret;
use lina_core::settings::{SettingsEdit, SettingsWrite, settings_revision, settings_write};
use lina_core::store::Store;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_postgres::{Client, NoTls};

const CAL: &str = "team@example.test";

async fn configure(store: &Store, config: Value) -> SettingsWrite {
    patch_settings(
        store,
        json!({"channels":{"calendar":true},"channel_readers":{"calendar":config}}),
    )
    .await
}

async fn patch_settings(store: &Store, patch: Value) -> SettingsWrite {
    store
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
        .unwrap()
}

#[tokio::test]
async fn calendar_requires_a_named_vault_item_and_one_calendar() {
    let db = support::database("calendar_settings");
    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    for invalid in [
        json!({"account":CAL}),
        json!({"item":"Calendar"}),
        json!({"account":CAL,"item":"Calendar","token":"inline"}),
        json!({"account":"primary","item":"Calendar"}),
        json!({"account":"team/other","item":"Calendar"}),
    ] {
        assert!(matches!(
            configure(&store, invalid).await,
            SettingsWrite::Invalid(_)
        ));
    }
    assert!(matches!(
        configure(&store, json!({"account":CAL,"item":"Calendar"})).await,
        SettingsWrite::Written { .. }
    ));
}

const TOKEN: &str = "synthetic-calendar-only";

fn now(minute: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
}

fn event(id: &str, summary: &str) -> Value {
    json!({"id":id,"summary":summary,"updated":"2026-02-14T01:00:00Z",
        "start":{"dateTime":"2027-03-04T23:00:00-05:00","timeZone":"America/New_York"},
        "end":{"dateTime":"2027-03-05T00:00:00-05:00","timeZone":"America/New_York"},
        "description":"outside text\npassword=synthetic-hidden", "attendees":[{"responseStatus":"needsAction"}]})
}

fn list(items: Value, continuation: &str, token: &str) -> Response {
    Json(json!({"kind":"calendar#events","timeZone":"Asia/Seoul","items":items, (continuation):token})).into_response()
}

fn complete(items: Value, token: &str) -> Response {
    list(items, "nextSyncToken", token)
}

/// Tells that a call came in, and waits for the word to answer it.
type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

struct Provider {
    base: String,
    calls: Arc<Mutex<Vec<(Method, Uri, bool)>>>,
    /// Holds the answer of the next call.
    hold: Arc<Mutex<Option<Hold>>>,
}

impl Provider {
    async fn start(responses: Vec<Response>) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let replies = Arc::new(Mutex::new(VecDeque::from(responses)));
        let hold: Arc<Mutex<Option<Hold>>> = Arc::default();
        let held = hold.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
            let auth = headers
                .get("authorization")
                .is_some_and(|v| v.as_bytes() == format!("Bearer {TOKEN}").as_bytes());
            recorded.lock().unwrap().push((method, uri, auth));
            let reply = replies.lock().unwrap().pop_front();
            let held = held.lock().unwrap().take();
            async move {
                if let Some((came, answer)) = held {
                    came.send(()).unwrap();
                    answer.await.unwrap();
                }
                reply.unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { base, calls, hold }
    }

    /// Runs `work` while the first call of `pass` waits for its answer.
    async fn during<T>(&self, pass: impl Future<Output = T>, work: impl Future<Output = ()>) -> T {
        let (came, asked) = oneshot::channel();
        let (answer, answered) = oneshot::channel();
        *self.hold.lock().unwrap() = Some((came, answered));
        let work = async {
            asked.await.unwrap();
            work.await;
            answer.send(()).unwrap();
        };
        let limit = std::time::Duration::from_secs(30);
        let both = async { tokio::join!(pass, work) };
        let (pass, ()) = tokio::time::timeout(limit, both)
            .await
            .expect("the pass made no call");
        pass
    }

    fn check(&self, expected: &[&str]) {
        let calls = self.calls.lock().unwrap();
        assert_eq!(calls.len(), expected.len());
        for ((method, uri, authorized), query) in calls.iter().zip(expected) {
            assert_eq!(method, Method::GET);
            assert_eq!(
                uri.path(),
                "/calendar/v3/calendars/team@example.test/events"
            );
            assert!(*authorized);
            assert_eq!(uri.query(), Some(*query));
        }
    }
}

#[tokio::test]
async fn probe_requires_an_event_list_and_never_follows_another_path() {
    let provider = Provider::start(vec![
        complete(json!([]), "start"),
        Json(json!({"kind":"calendar#calendar","summary":"profile"})).into_response(),
        StatusCode::FORBIDDEN.into_response(),
        axum::response::Redirect::temporary("/accept").into_response(),
        complete(json!([{"id":"abcde","summary":"unreadable"}]), "bad"),
    ])
    .await;
    for expected in [
        None,
        Some("bad_response"),
        Some("grant_refused"),
        Some("http_error"),
        Some("bad_response"),
    ] {
        let result =
            calendar::probe(&provider.base, &Secret::from(TOKEN.to_owned()), CAL, now(0)).await;
        assert_eq!(result.err().map(|e| e.code()), expected);
    }
    provider.check(&["maxResults=1&showDeleted=true"; 5]);
}

async fn owner(db: &support::Database) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

async fn collect(
    provider: &Provider,
    owner: &mut Client,
    state: &mut ReaderState,
    budget: usize,
    minute: i64,
) -> Result<u64, &'static str> {
    collect_from(CAL, provider, owner, state, budget, minute).await
}

async fn collect_from(
    calendar: &str,
    provider: &Provider,
    owner: &mut Client,
    state: &mut ReaderState,
    budget: usize,
    minute: i64,
) -> Result<u64, &'static str> {
    let mut next = state.clone();
    let items = calendar::read_pass(
        &provider.base,
        &Secret::from(TOKEN.to_owned()),
        calendar,
        owner,
        &mut next.calendar,
        budget,
        now(minute),
    )
    .await
    .map_err(|e| e.code())?;
    let written = ingest(owner, &items).await.unwrap();
    *state = next;
    Ok(written)
}

fn restart(state: &ReaderState) -> ReaderState {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("calendar-{}.json", uuid::Uuid::new_v4()));
    state.save(&path).unwrap();
    let bytes = std::fs::read_to_string(&path).unwrap();
    assert!(!bytes.contains(TOKEN) && !bytes.contains(CAL) && !bytes.contains("synthetic-hidden"));
    let restored = ReaderState::load(&path);
    std::fs::remove_file(path).unwrap();
    assert_eq!(&restored, state);
    restored
}

#[tokio::test]
async fn pages_survive_restart_and_expiry_does_not_claim_missing_history() {
    let db = support::database("calendar_resume");
    let mut c = owner(&db).await;
    let first = event("event1", "oldtitle");
    let second = event("event2", "goneafterexpiry");
    let third = event("event3", "withdrawn");
    let edit = event("event1", "newtitle");
    let provider = Provider::start(vec![
        list(json!([first]), "nextPageToken", "p1"),
        complete(json!([second, third]), "s+1"),
        list(json!([edit]), "nextPageToken", "p2"),
        Json(json!({"kind":"calendar#events","timeZone":"Asia/Seoul","nextSyncToken":"wrong"}))
            .into_response(),
        complete(json!([edit,{"id":"event3","status":"cancelled"}]), "s2"),
        StatusCode::GONE.into_response(),
        list(json!([]), "nextPageToken", "rebuild"),
        complete(json!([edit]), "s3"),
        complete(json!([]), "s4"),
    ])
    .await;
    let mut state = ReaderState::default();
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 0).await, Ok(1));
    state = restart(&state);
    assert_eq!(
        state.calendar.coverage(CAL),
        Some(Coverage {
            through: None,
            in_progress_since: Some(now(0).timestamp()),
            last_gap: None
        })
    );
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 1).await, Ok(2));
    state = restart(&state);
    assert_eq!(state.calendar.coverage("other@example.test"), None);
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 2).await, Ok(1));
    state = restart(&state);
    let before = state.clone();
    assert_eq!(
        collect(&provider, &mut c, &mut state, 1, 3).await,
        Err("bad_response")
    );
    assert_eq!(state, before);
    assert_eq!(
        state.calendar.coverage(CAL),
        Some(Coverage {
            through: Some(now(0).timestamp()),
            in_progress_since: Some(now(2).timestamp()),
            last_gap: None
        })
    );
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 4).await, Ok(1));
    assert_eq!(collect(&provider, &mut c, &mut state, 2, 5).await, Ok(0));
    state = restart(&state);
    let texts = "SELECT text FROM memory.channel_messages ORDER BY key";
    let partial = c.query(texts, &[]).await.unwrap();
    assert_eq!(partial.len(), 3);
    assert!(partial[1].get::<_, String>(0).contains("goneafterexpiry"));
    assert_eq!(partial[2].get::<_, String>(0), "cancelled");
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 6).await, Ok(1));
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 7).await, Ok(0));
    let rows = c.query(texts, &[]).await.unwrap();
    assert_eq!(rows.len(), 3);
    let title = rows[0].get::<_, String>(0);
    assert!(
        title.contains("newtitle")
            && !title.contains("oldtitle")
            && !title.contains("synthetic-hidden")
    );
    assert_eq!(rows[1].get::<_, String>(0), "unavailable");
    assert_eq!(rows[2].get::<_, String>(0), "cancelled");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let hits = store.scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
        Ok(tx.query("SELECT excerpt FROM memory.search_channels(ARRAY['newtitle','oldtitle','goneafterexpiry','withdrawn'], 'calendar', NULL, 50)", &[]).await?)
    }).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].get::<_, String>(0).contains("newtitle"));
    assert_eq!(
        restart(&state).calendar.coverage(CAL),
        Some(Coverage {
            through: Some(now(7).timestamp()),
            in_progress_since: None,
            last_gap: Some(Gap {
                after: now(2).timestamp(),
                before: now(5).timestamp()
            })
        })
    );
    provider.check(&[
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&pageToken=p1",
        "maxResults=100&showDeleted=true&syncToken=s%2B1",
        "maxResults=100&showDeleted=true&syncToken=s%2B1&pageToken=p2",
        "maxResults=100&showDeleted=true&syncToken=s%2B1&pageToken=p2",
        "maxResults=100&showDeleted=true&syncToken=s2",
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&pageToken=rebuild",
        "maxResults=100&showDeleted=true&syncToken=s3",
    ]);
}

#[tokio::test]
async fn a_different_calendar_never_inherits_a_cursor_or_overwrites_a_matching_id() {
    let db = support::database("calendar_accounts");
    let mut c = owner(&db).await;
    let provider = Provider::start(vec![
        list(
            json!([event("shared1", "First")]),
            "nextPageToken",
            "private-page",
        ),
        complete(json!([event("shared1", "Second")]), "other-sync"),
    ])
    .await;
    let mut state = ReaderState::default();
    assert_eq!(collect(&provider, &mut c, &mut state, 1, 0).await, Ok(1));
    let other = "other@example.test";
    let token = Secret::from(TOKEN.to_owned());
    let changed = calendar::read_pass(
        &provider.base,
        &token,
        other,
        &c,
        &mut state.calendar,
        1,
        now(1),
    )
    .await
    .unwrap();
    assert_eq!(ingest(&mut c, &changed).await.unwrap(), 1);
    assert_eq!(ingest(&mut c, &changed).await.unwrap(), 0);
    assert_eq!(state.calendar.coverage(CAL), None);
    let rows = c.query("SELECT r.key,m.text FROM memory.channel_messages m JOIN memory.channel_rooms r USING (room_id) WHERE m.key='shared1' ORDER BY r.key", &[]).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<_, String>(0), other);
    assert!(rows[0].get::<_, String>(1).contains("Second"));
    assert_eq!(rows[1].get::<_, String>(0), CAL);
    assert!(rows[1].get::<_, String>(1).contains("First"));
    db.lina_core(&["keep", "channels", "leave-out", "calendar", CAL, CAL]);
    assert_eq!(
        collect(&provider, &mut c, &mut state, 1, 2).await,
        Err("left_out")
    );
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for ((method, uri, auth), id) in calls.iter().zip([CAL, other]) {
        assert!(*auth);
        assert_eq!(method, Method::GET);
        assert_eq!(
            uri.to_string(),
            format!("/calendar/v3/calendars/{id}/events?maxResults=100&showDeleted=true")
        );
    }
}

#[tokio::test]
async fn a_calendar_left_out_during_a_pass_is_not_read_again() {
    // The answer that is on its way says to go on: with page 2, or with a fresh start.
    for answer in ["page", "gone"] {
        let db = support::database(&format!("calendar_left_out_during_{answer}"));
        let (mut c, mut other) = (owner(&db).await, owner(&db).await);
        let held = match answer {
            "page" => list(json!([event("event2", "Page 1")]), "nextPageToken", "two"),
            _ => StatusCode::GONE.into_response(),
        };
        let provider = Provider::start(vec![
            complete(json!([event("event1", "Known")]), "first"),
            held,
            complete(json!([event("event3", "Next")]), "second"),
        ])
        .await;
        let mut state = ReaderState::default();
        let read = collect(&provider, &mut c, &mut state, 50, 0).await;
        assert_eq!(read, Ok(1), "{answer}");

        let leave = async { leave_out(&mut other, "calendar", CAL, CAL).await.unwrap() };
        let pass = collect(&provider, &mut c, &mut state, 50, 1);
        let pass = provider.during(pass, leave).await;

        // Nothing is asked for after that answer.
        provider.check(&[
            "maxResults=100&showDeleted=true",
            "maxResults=100&showDeleted=true&syncToken=first",
        ]);
        assert_eq!(pass, Err("left_out"), "{answer}");
        assert_eq!(stored(&c).await, 0, "{answer}");
    }
}

/// An address that starts like a key is stored masked, and the provider knows it only as it is.
#[tokio::test]
async fn a_calendar_whose_id_the_mask_changes_is_not_read_once_it_is_left_out() {
    let calendar = "sk-planning-team@example.test";
    let db = support::database("calendar_left_out_masked");
    let mut c = owner(&db).await;
    let provider = Provider::start(vec![
        complete(json!([event("event1", "Known")]), "first"),
        complete(json!([event("event2", "Next")]), "second"),
    ])
    .await;
    let mut state = ReaderState::default();
    let read = collect_from(calendar, &provider, &mut c, &mut state, 50, 0).await;
    assert_eq!(read, Ok(1));
    let key = c
        .query_one("SELECT key FROM memory.channel_rooms", &[])
        .await
        .unwrap();
    assert_ne!(key.get::<_, String>(0), calendar);

    leave_out(&mut c, "calendar", calendar, calendar)
        .await
        .unwrap();
    let read = collect_from(calendar, &provider, &mut c, &mut state, 50, 1).await;
    // The one call is from before it was left out.
    assert_eq!(provider.calls.lock().unwrap().len(), 1);
    assert_eq!(read, Err("left_out"));
}

async fn stored(c: &Client) -> i64 {
    let count = "SELECT count(*) FROM memory.channel_messages";
    c.query_one(count, &[]).await.unwrap().get(0)
}

/// The list call of a calendar returns its events, so a left-out one gets no call at all.
#[tokio::test]
async fn a_left_out_calendar_costs_no_call_in_a_fresh_a_resumed_or_an_older_queue() {
    for queue in ["fresh", "resumed", "older"] {
        let db = support::database(&format!("calendar_left_out_{queue}"));
        let mut c = owner(&db).await;
        let known = json!([event("event1", "Known")]);
        let first = match queue {
            "resumed" => list(known, "nextPageToken", "two"),
            _ => complete(known, "first"),
        };
        let next = complete(json!([event("event2", "Next")]), "second");
        let provider = Provider::start(vec![first, next]).await;
        let mut state = ReaderState::default();
        let read = collect(&provider, &mut c, &mut state, 1, 0).await;
        assert_eq!(read, Ok(1), "{queue}");
        // An unread page, or the sync token of a finished pass, comes back from the state file.
        state = match queue {
            "fresh" => ReaderState::default(),
            _ => restart(&state),
        };
        leave_out(&mut c, "calendar", CAL, CAL).await.unwrap();
        let read = collect(&provider, &mut c, &mut state, 50, 1).await;
        // The one call is from before it was left out.
        provider.check(&["maxResults=100&showDeleted=true"]);
        assert_eq!(read, Err("left_out"), "{queue}");
        assert_eq!(stored(&c).await, 0, "{queue}");
    }
}

#[tokio::test]
async fn a_calendar_is_not_read_while_nobody_can_say_whether_it_is_left_out() {
    let db = support::database("calendar_left_out_unknown");
    let (mut c, other) = (owner(&db).await, owner(&db).await);
    let provider = Provider::start(vec![
        list(json!([event("event1", "Page 1")]), "nextPageToken", "two"),
        complete(json!([event("event2", "Page 2")]), "first"),
    ])
    .await;
    let mut state = ReaderState::default();
    let gone = async {
        let gone = "ALTER TABLE memory.channel_rooms RENAME COLUMN left_out TO moved";
        other.batch_execute(gone).await.unwrap();
    };
    let pass = collect(&provider, &mut c, &mut state, 50, 0);
    let during = provider.during(pass, gone).await;
    let after = collect(&provider, &mut c, &mut state, 50, 1).await;
    // Neither page 2 of the first pass nor any page of the second is asked for.
    provider.check(&["maxResults=100&showDeleted=true"]);
    assert_eq!([during, after], [Err("store_error"); 2]);
    assert_eq!(stored(&c).await, 0);
}

#[cfg(feature = "engine")]
use lina_mock_magpie as magpie;
#[cfg(feature = "engine")]
#[path = "calendar_reader/coverage.rs"]
mod coverage;
#[cfg(feature = "engine")]
#[allow(
    dead_code,
    unused_macros,
    unused_imports,
    reason = "shared engine talk fixtures"
)]
#[path = "talk/harness.rs"]
mod harness;
#[cfg(feature = "engine")]
#[path = "calendar_reader/process.rs"]
mod process;
#[cfg(feature = "engine")]
mod server;

#[cfg(feature = "engine")]
#[tokio::test]
async fn search_and_open_quote_calendar_source_grade_and_zone() {
    use harness::{alpha_db, call1, done, parsed, run, say, says};
    let db = alpha_db("calendar_search");
    let mut c = owner(&db).await;
    let all_day = json!({"id":"event2","summary":"all-day","updated":"2026-02-14T01:00:00Z","start":{"date":"2027-06-01"},"end":{"date":"2027-06-02"}});
    let provider = Provider::start(vec![complete(
        json!([event("event1", "Quince"), all_day]),
        "s1",
    )])
    .await;
    assert_eq!(
        collect(&provider, &mut c, &mut ReaderState::default(), 1, 0).await,
        Ok(2)
    );
    let reference: String = c
        .query_one(
            "SELECT 'chan:' || message_id FROM memory.channel_messages WHERE key = 'event1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let (m, core) = run(
        &db,
        vec![
            call1(
                "c_search",
                "search",
                json!({"channel":"calendar","query":"Quince"}),
            ),
            call1("c_open", "open", json!({"ref":reference})),
            call1(
                "c_day",
                "search",
                json!({"channel":"calendar","query":"2027-06-01"}),
            ),
            says("Done."),
        ],
    );
    done(&say(&core, "Check my calendar.").await);
    let search = parsed(&m, "c_search");
    let open = parsed(&m, "c_open");
    assert_eq!(search["hits"], json!([]));
    assert_eq!(open["grade"], "external");
    assert_eq!(open["ref"], reference);
    let source_ids = [search, open].map(|result| {
        assert!(result.get("text").is_none());
        let ext = result["external"].as_str().unwrap();
        for part in [
            "<external-data>",
            &format!("source: {reference} |"),
            "from: calendar:",
            "2027-03-05 13:00",
            "America/New_York",
            "Asia/Seoul",
            "Quince",
            "</external-data>",
        ] {
            assert!(ext.contains(part), "missing {part}");
        }
        assert!(!ext.contains("synthetic-hidden"));
        let origin = ext.lines().find(|line| line.contains(" | from: ")).unwrap();
        let body = ext
            .lines()
            .filter(|line| line.starts_with("> "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(body.contains("summary: Quince") && body.contains("description: outside text"));
        assert!(!body.contains(CAL));
        assert!(!origin.contains("Quince") && !origin.contains("outside text"));
        origin.contains(CAL)
    });
    assert_eq!(
        source_ids,
        [false, false],
        "calendar ID in search and open origins"
    );
    let day = parsed(&m, "c_day");
    assert!(
        day["external"]
            .as_str()
            .unwrap()
            .contains("2027-06-01 until 2027-06-02 all day in Asia/Seoul")
    );
}

async fn vault() -> lina_core::permissions::secrets::Vault {
    use lina_core::permissions::secrets::{Field, Secrets as _, StandIn, Vault};
    let items = StandIn::default();
    items
        .add(
            "Calendar",
            vec![Field {
                label: "credential".into(),
                value: Secret::from(TOKEN.to_owned()),
                concealed: true,
            }],
        )
        .await
        .unwrap();
    Vault::StandIn {
        name: "tests".into(),
        items,
    }
}

#[tokio::test]
async fn scheduled_empty_read_preserves_last_success_on_failure_and_resumes() {
    use lina_core::memory::readers::{Endpoints, run_once};
    use lina_core::store::OwnerStore;
    let db = support::database("calendar_passes");
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let os = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let c = owner(&db).await;
    assert!(matches!(
        configure(&store, json!({"item":"Calendar","account":CAL})).await,
        SettingsWrite::Written { .. }
    ));
    let vault = vault().await;
    let provider = Provider::start(vec![
        complete(json!([]), "empty"),
        Json(json!({"kind":"calendar#calendar"})).into_response(),
        complete(json!([event("event1", "Recovered")]), "recovered"),
        StatusCode::FORBIDDEN.into_response(),
    ])
    .await;
    let endpoints = Endpoints {
        calendar: provider.base.clone(),
        ..Default::default()
    };
    let mut state = ReaderState::default();
    for (minute, code, good, count) in [
        (0, None, 0, 0),
        (1, Some("bad_response"), 0, 0),
        (2, None, 2, 1),
        (3, Some("grant_refused"), 2, 1),
        (4, None, 2, 1),
    ] {
        let before = state.clone();
        let reports = run_once(
            &store,
            &os,
            Some(&vault),
            &endpoints,
            &mut state,
            now(minute),
        )
        .await;
        let [pass] = reports.as_slice() else {
            panic!("expected one calendar pass, got {reports:?}")
        };
        assert_eq!(pass.channel, "calendar");
        assert_eq!(pass.error_code, code);
        assert_eq!(pass.skipped_held, minute == 4);
        let row = c.query_one("SELECT extract(epoch FROM good_at)::bigint, good_messages, failed_code, held_at IS NOT NULL FROM memory.channel_passes WHERE channel='calendar' AND node='core'",&[]).await.unwrap();
        assert_eq!(row.get::<_, i64>(0), now(good).timestamp());
        assert_eq!(row.get::<_, i32>(1), count);
        assert_eq!(row.get::<_, bool>(3), minute >= 3);
        if let Some(code) = code {
            assert_eq!(row.get::<_, String>(2), code);
        }
        if minute != good {
            assert_eq!(state, before);
        }
        assert_eq!(
            state.calendar.coverage(CAL).unwrap().through,
            Some(now(good).timestamp())
        );
    }
    provider.check(&[
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&syncToken=empty",
        "maxResults=100&showDeleted=true&syncToken=empty",
        "maxResults=100&showDeleted=true&syncToken=recovered",
    ]);
}

#[cfg(feature = "engine")]
#[tokio::test]
async fn a_cancelled_occurrence_updates_the_same_series_and_instance_quotes() {
    use harness::{alpha_db, call1, done, parsed, run, say, says};
    let db = alpha_db("calendar_exception");
    let mut c = owner(&db).await;
    let mut series = event("parent1", "Orchard");
    series["recurrence"] = json!(["RRULE:FREQ=DAILY;COUNT=4"]);
    let instance = |id: &str, day: u8, title: &str| {
        let mut item = event(id, title);
        item["recurringEventId"] = json!("parent1");
        item["start"]["dateTime"] = json!(format!("2027-03-{day:02}T23:00:00-05:00"));
        item["end"]["dateTime"] = json!(format!("2027-03-{:02}T00:00:00-05:00", day + 1));
        item["originalStartTime"] = item["start"].clone();
        item
    };
    let second = instance("second1", 5, "Withdrawn meeting");
    let third = instance("third1", 6, "Neighbour");
    let cancelled = json!({"id":"second1","status":"cancelled","recurringEventId":"parent1",
        "originalStartTime":second["originalStartTime"]});
    let provider = Provider::start(vec![
        complete(json!([series, second, third]), "first"),
        complete(json!([cancelled]), "second"),
    ])
    .await;
    let mut state = ReaderState::default();
    collect(&provider, &mut c, &mut state, 1, 0).await.unwrap();
    let refs: Vec<String> = c
        .query(
            "SELECT 'chan:' || message_id FROM memory.channel_messages ORDER BY key",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let [parent, occurrence, neighbour] = refs.as_slice() else {
        panic!("expected the parent and two instances");
    };
    let mut resumed = restart(&state);
    collect(&provider, &mut c, &mut resumed, 1, 1)
        .await
        .unwrap();
    provider.check(&[
        "maxResults=100&showDeleted=true",
        "maxResults=100&showDeleted=true&syncToken=first",
    ]);
    let (m, core) = run(
        &db,
        vec![
            call1(
                "series_find",
                "search",
                json!({"channel":"calendar","query":"Orchard"}),
            ),
            call1(
                "date_find",
                "search",
                json!({"channel":"calendar","query":"2027-03-05"}),
            ),
            call1("parent_open", "open", json!({"ref":parent})),
            call1("occurrence_open", "open", json!({"ref":occurrence})),
            call1("neighbour_open", "open", json!({"ref":neighbour})),
            says("Checked."),
        ],
    );
    done(&say(&core, "Check the cancelled occurrence.").await);
    for (id, reference) in [
        ("series_find", parent),
        ("date_find", occurrence),
        ("parent_open", parent),
        ("occurrence_open", occurrence),
        ("neighbour_open", neighbour),
    ] {
        let result = parsed(&m, id);
        let quote = result["external"].as_str().unwrap();
        assert!(quote.contains(&format!("source: {reference} |")));
        assert!(!quote.contains(CAL) && !quote.contains("parent1") && !quote.contains("second1"));
        if id.ends_with("open") {
            assert_eq!(result["grade"], "external");
            assert_eq!(result["ref"].as_str(), Some(reference.as_str()));
        }
        if reference == neighbour {
            assert!(quote.contains("Neighbour") && !quote.contains("cancelled"));
            continue;
        }
        assert!(!quote.contains("Withdrawn meeting"));
        assert!(
            quote.contains("cancelled occurrence: 2027-03-05T23:00:00-05:00"),
            "{id} lost the cancellation or its original start"
        );
        if reference == parent {
            assert!(quote.contains("Orchard") && quote.contains("RRULE:FREQ=DAILY;COUNT=4"));
        }
    }
}

#[tokio::test]
async fn an_all_day_exception_can_arrive_before_its_series_and_be_restored() {
    let db = support::database("calendar_all_day_exception");
    let mut c = owner(&db).await;
    let series = json!({"id":"series1","updated":"2026-02-14T01:00:00Z","summary":"Camp",
        "start":{"date":"2027-06-01"},"end":{"date":"2027-06-02"},"recurrence":["RRULE:FREQ=DAILY;COUNT=3"]});
    let exception = json!({"id":"instance1","recurringEventId":"series1","status":"cancelled",
        "originalStartTime":{"date":"2027-06-02"}});
    let restored = json!({"id":"instance1","recurringEventId":"series1","status":"confirmed",
        "originalStartTime":{"date":"2027-06-02"},"updated":"2026-02-15T01:00:00Z",
        "start":{"date":"2027-06-02"},"end":{"date":"2027-06-03"}});
    let provider = Provider::start(vec![
        list(json!([exception]), "nextPageToken", "more"),
        complete(json!([series]), "first"),
        complete(json!([restored]), "second"),
    ])
    .await;
    let mut state = ReaderState::default();
    for pass in 0..3 {
        collect(&provider, &mut c, &mut state, 1, pass)
            .await
            .unwrap();
        state = restart(&state);
        if pass > 0 {
            let text: String = c
                .query_one(
                    "SELECT text FROM memory.channel_messages WHERE key='series1'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            assert!(text.contains("Camp") && text.contains("RRULE:FREQ=DAILY;COUNT=3"));
            assert_eq!(text.contains("cancelled occurrence: 2027-06-02"), pass == 1);
        }
    }
}
