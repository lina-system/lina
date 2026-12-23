//! The capture domain on a migrated store and a served core (lina#1966): one writer for each kind of source, coverage
//! read with a fixed clock, the outside screen summaries through a stand-in program, and the routes.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, SubsecRound as _, TimeDelta, Utc};
use lina_core::capture::CaptureError;
use lina_core::capture::coverage::{self, Recorded, Report, State, Switch, rfc3339};
use lina_core::capture::outside::{self, Import};
use lina_core::capture::sources::{self, Kind, Listed, NewSource, Source};
use lina_core::capture::writer::{self, Kept, Observation, Outcome};
use lina_core::store::{Store, Transaction};
use lina_mock_magpie as magpie;
use reqwest::Method;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

const SECRET: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
const MASK: &str = "«redacted-secret»";
const LIMIT: Duration = Duration::from_secs(20);

fn at(minute: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_790_000_000 - 1_790_000_000 % 3600, 0).unwrap()
        + TimeDelta::minutes(minute)
}

fn new(instance: &str, kind: Kind, observes: &str) -> NewSource {
    NewSource {
        instance: instance.to_owned(),
        kind,
        observes: observes.to_owned(),
        device: "laptop".to_owned(),
        description: "A synthetic source.".to_owned(),
        raw_retention_days: Some(30),
        never_capture: "default".to_owned(),
        stall_after_seconds: 5 * 60,
        enabled: true,
    }
}

fn seen(event: &str, text: &str, minute: i64) -> Observation {
    Observation {
        native_event_id: event.to_owned(),
        revision: None,
        text: text.to_owned(),
        fields: serde_json::Map::new(),
        observed_at: rfc3339(at(minute)),
        observed_until: None,
    }
}

fn report(from: i64, until: i64, read: Option<i64>) -> Report {
    Report {
        from: rfc3339(at(from)),
        until: rfc3339(at(until)),
        switch: Switch::On,
        blocked: None,
        last_read_at: read.map(|minute| rfc3339(at(minute))),
        oldest_pending_at: None,
        dropped: 0,
    }
}

async fn open(name: &str) -> (support::Database, Store, Client) {
    let db = support::database(name);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    (db, store, owner)
}

async fn within<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, CaptureError>,
) -> Result<R, CaptureError> {
    store.shared(async |tx| Ok(work(tx).await)).await.unwrap()
}

async fn register(store: &Store, new: &NewSource) -> Source {
    within(store, async |tx| sources::register(tx, new).await)
        .await
        .unwrap()
}

async fn stream(store: &Store, source: &Source, items: &[Observation], minute: i64) -> Vec<Kept> {
    within(store, async |tx| {
        writer::stream(tx, source, items, at(minute)).await
    })
    .await
    .unwrap()
}

async fn cover(store: &Store, source: &Source, given: &Report) -> Recorded {
    within(store, async |tx| {
        let checked = coverage::check(source, given, at(1000))?;
        coverage::record(tx, source, &checked).await
    })
    .await
    .unwrap()
}

async fn listed(store: &Store, instance: &str) -> Listed {
    within(store, async |tx| sources::list(tx).await)
        .await
        .unwrap()
        .into_iter()
        .find(|l| l.source.instance == instance)
        .unwrap()
}

async fn count(client: &Client, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table}");
    client.query_one(&sql, &[]).await.unwrap().get(0)
}

fn outcomes(kept: &[Kept]) -> Vec<Outcome> {
    kept.iter().map(|k| k.outcome).collect()
}

#[tokio::test]
async fn a_new_source_of_an_existing_kind_is_one_row() {
    let (_db, store, owner) = open("capture_one_row").await;
    register(&store, &new("desk-screen", Kind::Stream, "screen")).await;
    let second = register(&store, &new("glasses-speech", Kind::Stream, "speech")).await;
    assert_eq!(count(&owner, "capture.sources").await, 2);
    let kept = stream(&store, &second, &[seen("e1", "Good morning.", 0)], 1).await;
    assert_eq!(kept[0].original.as_ref().unwrap().grade, "external");

    let again = register(&store, &new("glasses-speech", Kind::Stream, "speech")).await;
    assert_eq!(again.id, second.id);
    let other = new("glasses-speech", Kind::Periodic, "speech");
    let taken = within(&store, async |tx| sources::register(tx, &other).await).await;
    assert!(matches!(taken, Err(CaptureError::Taken(_))));
}

#[tokio::test]
async fn a_retry_is_one_original_and_a_second_occurrence_an_edit_and_a_second_holder_are_more() {
    let (_db, store, owner) = open("capture_identity").await;
    let source = register(&store, &new("desk-text", Kind::Stream, "typed_text")).await;
    let first = stream(&store, &source, &[seen("e1", "Same words.", 0)], 1).await;
    let retry = stream(&store, &source, &[seen("e1", "Same words.", 0)], 9).await;
    assert_eq!(outcomes(&retry), [Outcome::Repeated]);
    assert_eq!(retry[0].original, first[0].original);
    let id: i64 = owner
        .query_one("SELECT original_id FROM capture.originals", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(first[0].original.as_ref().unwrap().id, id);
    let reference = &first[0].original.as_ref().unwrap().reference;
    assert_eq!(reference.source_owner, "capture");
    assert_eq!(reference.source_instance, "desk-text");
    assert_eq!(reference.native_event_id, "e1");
    assert_eq!(reference.observed_at, rfc3339(at(0)));
    assert_eq!(reference.received_at, rfc3339(at(1)));
    assert_eq!(reference.holder, "owner");

    let second = stream(&store, &source, &[seen("e2", "Same words.", 5)], 6).await;
    assert_eq!(outcomes(&second), [Outcome::Kept]);
    assert_eq!(count(&owner, "capture.originals").await, 2);
    assert_eq!(count(&owner, "capture.payloads").await, 1);

    let edit = stream(&store, &source, &[seen("e1", "Other words.", 0)], 7).await;
    assert_eq!(outcomes(&edit), [Outcome::Kept]);
    let edited = &edit[0].original.as_ref().unwrap().reference;
    assert_eq!(edited.native_event_id, reference.native_event_id);
    assert_ne!(edited.revision, reference.revision);

    let named = |text: &str| Observation {
        revision: Some("v1".to_owned()),
        ..seen("e3", text, 0)
    };
    stream(&store, &source, &[named("Version one.")], 8).await;
    let changed = stream(&store, &source, &[named("Changed in place.")], 8).await;
    assert_eq!(outcomes(&changed), [Outcome::Conflict]);

    let person: i64 = owner
        .query_one(
            "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let holder = format!("roster:{person}");
    let theirs = within(&store, async |tx| {
        tx.query_one("SELECT set_config('lina.holder', $1, true)", &[&holder])
            .await?;
        assert!(sources::list(tx).await?.is_empty());
        let own = sources::register(tx, &new("desk-text", Kind::Stream, "typed_text")).await?;
        writer::stream(tx, &own, &[seen("e1", "Same words.", 0)], at(9)).await
    })
    .await
    .unwrap();
    assert_eq!(outcomes(&theirs), [Outcome::Kept]);
    let original = theirs[0].original.as_ref().unwrap();
    assert_eq!(original.reference.holder, holder);
    assert_eq!(
        original.payload_sha256,
        first[0].original.as_ref().unwrap().payload_sha256
    );
    assert_eq!(count(&owner, "capture.originals").await, 5);
    assert_eq!(count(&owner, "capture.payloads").await, 3);
}

#[tokio::test]
async fn every_writer_masks_every_text_field_before_it_keeps() {
    let (_db, store, owner) = open("capture_masks").await;
    let secret = |event: &str| {
        let mut item = seen(
            event,
            &format!(
                "The token is {SECRET} today. Sora Vale (010-1234-5678) paid with 4111 1111 1111 1111 from 계좌번호 110-234-567890, ID 900101-1234567."
            ),
            0,
        );
        item.fields = json!({
            "title": format!("Notes {SECRET}"),
            "site": {"url": "https://user:hunter22@example.test/?access_token=abcdef123456"},
            "password": "hunter22",
            "account_number": "110234567890",
            "who": "Sora Vale, 010-1234-5678",
        })
        .as_object()
        .unwrap()
        .clone();
        item
    };
    let import = NewSource {
        raw_retention_days: None,
        ..new("phone-import", Kind::Submission, "import")
    };
    let import = register(&store, &import).await;
    assert_eq!(import.raw_retention_days, None);
    let reader = register(&store, &new("desk-reader", Kind::Periodic, "screen")).await;
    let live = register(&store, &new("desk-live", Kind::Stream, "screen")).await;
    within(&store, async |tx| {
        writer::submission(tx, &import, &secret("a"), at(1)).await?;
        writer::periodic(tx, &reader, &[secret("b")], &report(0, 1, Some(1)), at(1)).await?;
        writer::stream(tx, &live, &[secret("c")], at(1)).await
    })
    .await
    .unwrap();
    assert_eq!(count(&owner, "capture.originals").await, 3);
    let stored: String = owner
        .query_one(
            "SELECT string_agg(row_to_json(o)::text, '') || (SELECT string_agg(p.text, '') FROM capture.payloads AS p)
             FROM capture.originals AS o",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    for word in [
        SECRET,
        "hunter22",
        "abcdef123456",
        "4111",
        "567890",
        "900101",
    ] {
        assert!(!stored.contains(word), "{word} was kept in {stored}");
    }
    assert!(stored.contains("The token is"));
    assert_eq!(stored.matches("Sora Vale").count(), 4);
    assert_eq!(stored.matches("010-1234-5678").count(), 4);

    // Two masked names could become one, so the name is refused and the batch keeps nothing.
    let batch = [seen("fine", "Words.", 0), seen(SECRET, "Words.", 0)];
    let refused = within(&store, async |tx| {
        writer::stream(tx, &live, &batch, at(2)).await
    })
    .await;
    assert!(matches!(&refused, Err(CaptureError::Invalid(m)) if !m.contains(SECRET)));
    assert_eq!(count(&owner, "capture.originals").await, 3);

    let wrong = within(&store, async |tx| {
        writer::stream(tx, &import, &[seen("d", "Words.", 0)], at(2)).await
    })
    .await;
    assert!(matches!(wrong, Err(CaptureError::Invalid(_))));
}

#[tokio::test]
async fn a_mobile_number_stays_in_screen_text_and_speech_beside_numbers_that_are_masked() {
    let (_db, store, owner) = open("capture_phones").await;
    for observes in ["screen", "speech"] {
        let source = register(&store, &new(observes, Kind::Stream, observes)).await;
        let said = |card: &str, id: &str| {
            format!(
                "국민은행 010-1234-5678, 01012345678, +82 10-1234-5678, +821012345678. Card {card}, ID {id}."
            )
        };
        let given = said("4111 1111 1111 1111", "900101-1234567");
        let mut item = seen("e1", &given, 0);
        item.fields = json!({"title": given, "phone": "+82 10-1234-5678"})
            .as_object()
            .unwrap()
            .clone();
        let kept = stream(&store, &source, &[item], 1).await;
        let id = kept[0].original.as_ref().unwrap().id;
        let row = owner
            .query_one(
                "SELECT p.text, o.fields FROM capture.originals AS o
                 JOIN capture.payloads AS p ON p.sha256 = o.payload_sha256 WHERE o.original_id = $1",
                &[&id],
            )
            .await
            .unwrap();
        let masked = said(MASK, MASK);
        assert_eq!(row.get::<_, String>(0), masked, "{observes}");
        assert_eq!(
            row.get::<_, Value>(1),
            json!({"title": masked, "phone": "+82 10-1234-5678"})
        );
    }
}

#[tokio::test]
async fn coverage_tells_suspended_revoked_stale_blocked_and_recovered_apart() {
    let (_db, store, _owner) = open("capture_coverage").await;
    let source = register(&store, &new("desk-screen", Kind::Stream, "screen")).await;
    let now = async |minute: i64| {
        listed(&store, "desk-screen")
            .await
            .state(at(minute))
            .unwrap()
    };
    assert_eq!(now(0).await, (State::NotRecorded, None));

    stream(&store, &source, &[seen("e1", "A window.", 1)], 1).await;
    let first = report(0, 10, Some(10));
    assert_eq!(cover(&store, &source, &first).await, Recorded::Recorded);
    assert_eq!(cover(&store, &source, &first).await, Recorded::Repeated);
    let changed = Report {
        dropped: 3,
        ..first
    };
    assert_eq!(cover(&store, &source, &changed).await, Recorded::Conflict);
    assert_eq!(now(12).await, (State::Covered, None));
    // The machine sleeps from 10 to 40: no report says anything about that time.
    assert_eq!(now(30).await, (State::NotRecorded, None));

    let revoked = Report {
        blocked: Some("grant_revoked".to_owned()),
        ..report(40, 50, None)
    };
    cover(&store, &source, &revoked).await;
    let reason = Some("grant_revoked".to_owned());
    assert_eq!(now(50).await, (State::Blocked, reason.clone()));

    // The process reports again, but its last good read is still the one of minute 10.
    cover(&store, &source, &report(50, 60, None)).await;
    assert_eq!(now(60).await, (State::Stalled, None));
    let latest = listed(&store, "desk-screen").await.latest.unwrap();
    assert_eq!(latest.last_read_at, Some(at(10)));
    assert_eq!(latest.last_keep_at, Some(at(1)));

    let provider = Report {
        blocked: Some("provider_blocked".to_owned()),
        oldest_pending_at: Some(rfc3339(at(61))),
        dropped: 2,
        ..report(60, 70, Some(70))
    };
    cover(&store, &source, &provider).await;
    let latest = listed(&store, "desk-screen").await.latest.unwrap();
    assert_eq!(
        (latest.oldest_pending_at, latest.dropped),
        (Some(at(61)), 2)
    );

    cover(&store, &source, &report(70, 80, Some(80))).await;
    assert_eq!(now(81).await, (State::Covered, None));

    let read = within(&store, async |tx| {
        coverage::read(tx, &source, at(0), at(90)).await
    })
    .await
    .unwrap();
    let told: Vec<_> = coverage::timeline(&read, source.stall_after, at(0), at(90))
        .into_iter()
        .map(|s| ((s.from - at(0)).num_minutes(), s.state, s.reason))
        .collect();
    assert_eq!(
        told,
        [
            (0, State::Covered, None),
            (10, State::NotRecorded, None),
            (40, State::Blocked, reason),
            (50, State::Stalled, None),
            (60, State::Blocked, Some("provider_blocked".to_owned())),
            (70, State::Covered, None),
            (80, State::NotRecorded, None),
        ]
    );
}

/// A stand-in for the outside tool's command. It notes each call and prints `lines`.
fn stand_in(name: &str, script: &str) -> (PathBuf, PathBuf) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (program, calls) = (dir.join("summaries"), dir.join("calls"));
    let _ = fs::remove_file(&calls);
    fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$@ ${{LINA_STORE_OWNER_DSN-none}}\" >> '{}'\n{script}\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    (program, calls)
}

fn summary(id: &str, from: i64, until: i64) -> String {
    json!({"id": id, "from": rfc3339(at(from)), "until": rfc3339(at(until)),
        "text": "Wrote a letter.", "title": format!("Editor {SECRET}")})
    .to_string()
}

async fn switch_outside(store: &Store, enabled: bool, minute: i64) {
    let id = listed(store, outside::INSTANCE).await.source.id;
    within(store, async |tx| {
        sources::set_enabled(tx, id, enabled, at(minute)).await
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_outside_program_runs_only_while_the_owner_has_its_source_switched_on() {
    let (_db, store, owner) = open("capture_outside_off").await;
    let (program, calls) = stand_in(
        "capture_outside_off",
        &format!("echo '{}'", summary("s1", 26, 28)),
    );
    let pass = async |since: i64, now: i64| {
        outside::import(&store, &program, LIMIT, "core", at(since), at(now))
            .await
            .unwrap()
    };
    for (since, now) in [(0, 10), (10, 20)] {
        assert_eq!(pass(since, now).await, Import::Off);
        let source = listed(&store, outside::INSTANCE).await;
        assert_eq!(source.state(at(now)), Some((State::Off, None)));
    }
    assert!(!calls.exists(), "the program ran while its source was off");
    assert_eq!(count(&owner, "capture.originals").await, 0);

    switch_outside(&store, true, 25).await;
    let Import::Read(kept) = pass(20, 30).await else {
        panic!("the program did not run once the source was on");
    };
    assert_eq!(outcomes(&kept), [Outcome::Kept]);
    pass(30, 130).await;
    pass(130, 140).await;

    switch_outside(&store, false, 140).await;
    for (since, now) in [(140, 150), (150, 160)] {
        assert_eq!(pass(since, now).await, Import::Off);
    }
    // The program still prints the summary of minute 26, which is before each of these switches.
    switch_outside(&store, true, 165).await;
    assert_eq!(pass(160, 170).await, Import::Read(vec![]));
    switch_outside(&store, false, 172).await;
    switch_outside(&store, true, 175).await;
    assert_eq!(pass(170, 180).await, Import::Read(vec![]));
    let latest = listed(&store, outside::INSTANCE).await.latest.unwrap();
    assert_eq!((latest.from, latest.until), (at(175), at(180)));
    // It asks an hour back, but never for time before the switch.
    let asked =
        |from: i64, until: i64| format!("{} {} none", rfc3339(at(from)), rfc3339(at(until)));
    assert_eq!(
        fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            asked(25, 30),
            asked(25, 130),
            asked(70, 140),
            asked(165, 170),
            asked(175, 180)
        ]
    );
}

#[tokio::test]
async fn an_outside_summary_never_counts_a_screen_lina_read_and_ends_when_lina_reads() {
    let (_db, store, owner) = open("capture_outside").await;
    let (program, calls) = stand_in(
        "capture_outside",
        &format!(
            "cat <<'END'\n{}\n{}\nEND",
            summary("s1", 0, 10),
            summary("s2", 10, 20)
        ),
    );
    let pass = async |since: i64, now: i64| {
        outside::import(&store, &program, LIMIT, "core", at(since), at(now))
            .await
            .unwrap()
    };
    let elsewhere = rows_elsewhere(&owner).await;
    assert_eq!(pass(19, 20).await, Import::Off);
    switch_outside(&store, true, 0).await;
    let Import::Read(kept) = pass(20, 21).await else {
        panic!("the summaries were not read");
    };
    assert_eq!(outcomes(&kept), [Outcome::Kept, Outcome::Kept]);
    assert_eq!(kept[0].original.as_ref().unwrap().grade, "external");
    let Import::Read(again) = pass(21, 31).await else {
        panic!("the second pass did not read");
    };
    assert_eq!(outcomes(&again), [Outcome::Repeated, Outcome::Repeated]);
    let source = listed(&store, outside::INSTANCE).await;
    assert_eq!(source.originals, 2);
    assert!(
        source
            .source
            .description
            .contains("does not delete that tool's own copy")
    );
    assert_eq!(source.state(at(31)), Some((State::Covered, None)));
    let title: String = owner
        .query_one(
            "SELECT fields->>'title' FROM capture.originals LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(title.starts_with("Editor") && !title.contains(SECRET));

    // LINA's own read of minute 15 arrives after the summary of 10 to 20 was kept.
    let screen = register(&store, &new("desk-screen", Kind::Stream, "screen")).await;
    stream(&store, &screen, &[seen("r1", "Wrote a letter.", 15)], 32).await;
    assert_eq!(listed(&store, outside::INSTANCE).await.originals, 1);
    assert_eq!(listed(&store, "desk-screen").await.originals, 1);

    let late = Observation {
        observed_until: Some(rfc3339(at(20))),
        ..seen("s3", "Wrote a letter.", 10)
    };
    let (refused, _) = within(&store, async |tx| {
        writer::periodic(tx, &source.source, &[late], &report(31, 33, None), at(33)).await
    })
    .await
    .unwrap();
    assert_eq!(outcomes(&refused), [Outcome::Cut]);

    let before = fs::read_to_string(&calls).unwrap();
    assert_eq!(before.lines().count(), 2);
    assert!(before.lines().all(|call| call.ends_with(" none")));
    assert_eq!(pass(33, 43).await, Import::Cut);
    assert_eq!(fs::read_to_string(&calls).unwrap(), before);
    let ended = listed(&store, outside::INSTANCE).await;
    assert_eq!(ended.state(at(43)), Some((State::Off, None)));
    // Switching it on again does not bring it back.
    switch_outside(&store, true, 43).await;
    assert_eq!(pass(43, 53).await, Import::Cut);
    assert_eq!(fs::read_to_string(&calls).unwrap(), before);
    assert!(!listed(&store, outside::INSTANCE).await.source.enabled);
    let off = ended.latest.unwrap();
    assert_eq!(
        (off.from, off.until, off.switch),
        (at(33), at(43), Switch::Off)
    );
    assert_eq!(rows_elsewhere(&owner).await, elsewhere);
}

#[tokio::test]
async fn a_failed_outside_program_keeps_nothing_and_shows_in_coverage() {
    let (_db, store, owner) = open("capture_outside_failed").await;
    let cases = [
        (
            "capture_fails",
            format!("echo '{}'; exit 3", summary("s1", 0, 10)),
            "command_failed",
        ),
        (
            "capture_garbled",
            format!("echo '{}'; echo half", summary("s1", 0, 10)),
            "output_invalid",
        ),
        (
            "capture_backwards",
            format!(
                "echo '{}'; echo '{}'",
                summary("s1", 0, 10),
                summary("s2", 10, 0)
            ),
            "output_invalid",
        ),
    ];
    let missing = Path::new("/nonexistent/summaries");
    let off = outside::import(&store, missing, LIMIT, "core", at(19), at(20)).await;
    assert_eq!(off.unwrap(), Import::Off);
    switch_outside(&store, true, 0).await;
    for (n, (name, script, code)) in (0..).zip(cases) {
        let (program, _) = stand_in(name, &script);
        let (since, now) = (at(20 + n), at(21 + n));
        let told = outside::import(&store, &program, LIMIT, "core", since, now)
            .await
            .unwrap();
        assert_eq!(told, Import::Failed(code));
        let state = listed(&store, outside::INSTANCE).await.state(now);
        assert_eq!(state, Some((State::Blocked, Some(code.to_owned()))));
    }
    let told = outside::import(&store, missing, LIMIT, "core", at(23), at(24))
        .await
        .unwrap();
    assert_eq!(told, Import::Failed("command_missing"));
    assert_eq!(count(&owner, "capture.originals").await, 0);
}

struct Api {
    core: server::Core,
    client: reqwest::Client,
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        from: &str,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let base = self.core.agents.strip_suffix("/agents").unwrap();
        let mut request = self
            .client
            .request(method, format!("{base}{path}"))
            .header("x-lina-token", server::TOKEN)
            .header("x-lina-client", "web")
            .header("x-forwarded-for", from);
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    async fn ok(&self, method: Method, path: &str, body: Option<&Value>) -> Value {
        let (status, answer) = self.call(method, path, server::OWNER_ADDRESS, body).await;
        assert_eq!(status, 200, "{path}: {answer}");
        answer
    }
}

fn serve(db: &support::Database, name: &str) -> (Api, magpie::Magpie) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let model = magpie::Magpie::start(vec![]);
    let args = server::owner_args(&dir);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = server::Core::start_with_args(db, &model, &args);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    (Api { core, client }, model)
}

/// A digest of the rows of every table outside the capture schema.
async fn rows_elsewhere(owner: &Client) -> BTreeMap<String, String> {
    let tables = owner
        .query(
            "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
             WHERE schemaname NOT IN ('capture', 'pg_catalog', 'information_schema')",
            &[],
        )
        .await
        .unwrap();
    let mut digests = BTreeMap::new();
    for table in tables {
        let table: String = table.get(0);
        let sql = format!(
            "SELECT coalesce(md5(string_agg(t::text, '|' ORDER BY t::text)), '') FROM {table} AS t"
        );
        digests.insert(table, owner.query_one(&sql, &[]).await.unwrap().get(0));
    }
    digests
}

#[tokio::test]
async fn every_route_of_the_domain_leaves_the_rest_of_the_store_as_it_was() {
    let (db, _store, owner) = open("capture_routes").await;
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    owner
        .batch_execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, grade, content, content_sha256, ts)
             VALUES ('m1', 'agent', 'alpha', 'user', 'owner', 'agent', 'owner', 'Hello.', 'x', '2026-12-01T00:00:00Z')",
        )
        .await
        .unwrap();
    owner
        .batch_execute(
            "INSERT INTO public.settings (rev, by, base, settings)
             VALUES (1, '{\"kind\": \"cli\"}', 0, '{\"channels\": {\"messages\": true, \"slack\": false, \"discord\": true}}')",
        )
        .await
        .unwrap();
    let just_now = DateTime::<Utc>::from(std::time::SystemTime::now());
    let just_now = rfc3339(just_now.trunc_subsecs(0));
    let old = "2026-12-01T00:00:00Z";
    for (did, channel, at, more) in [
        ("pass", "talk", old, "4"),
        ("failed", "sms", old, "grant_refused"),
        ("pass", "messages", just_now.as_str(), "2"),
        ("pass", "slack", just_now.as_str(), "1"),
    ] {
        db.lina_core(&["keep", "channels", did, channel, "mac-a", at, more]);
    }
    // The core's scheduler would move a due routine on at any moment.
    owner
        .batch_execute("UPDATE public.routines SET state = 'off'")
        .await
        .unwrap();
    let (api, model) = serve(&db, "capture_routes");
    let before = rows_elsewhere(&owner).await;

    // The contract names the operations, so a new one has to be driven here too.
    let contract: Value =
        serde_norway::from_str(include_str!("../../contracts/openapi/capture.yaml")).unwrap();
    let mut undriven: Vec<String> = contract["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            let methods = item.as_object().unwrap().keys();
            methods.map(move |m| format!("{} {path}", m.to_uppercase()))
        })
        .collect();
    let mut drive =
        async |method: Method, path: &str, id: &str, query: &str, body: Option<Value>| {
            undriven.retain(|op| *op != format!("{method} {path}"));
            let path = path.replace("{id}", id);
            let (status, _) = api
                .call(
                    method.clone(),
                    &format!("{path}{query}"),
                    server::OTHER_ADDRESS,
                    body.as_ref(),
                )
                .await;
            assert_eq!(status, 403, "{method} {path} from another device");
            api.ok(method, &format!("{path}{query}"), body.as_ref())
                .await
        };
    let now: DateTime<Utc> = std::time::SystemTime::now().into();
    let time = |minutes: i64| rfc3339(now - TimeDelta::minutes(minutes));
    let new = json!({"instance": "desk-screen", "kind": "stream", "observes": "screen", "device": "laptop",
        "description": "The text of the screen.", "raw_retention_days": 30, "stall_after_seconds": 300, "enabled": true});
    let source = drive(Method::POST, "/capture/sources", "", "", Some(new)).await;
    assert_eq!(
        (&source["grade"], &source["never_capture"]),
        (&json!("external"), &json!("default"))
    );
    let id = source["id"].as_str().unwrap();
    let item =
        json!({"native_event_id": "e1", "text": format!("token {SECRET}"), "observed_at": time(2)});
    let kept = drive(
        Method::POST,
        "/capture/sources/{id}/originals",
        id,
        "",
        Some(json!({"items": [item]})),
    )
    .await;
    // The refused call from the other device kept nothing, so this is the first one.
    assert_eq!(kept["items"][0]["outcome"], "kept");
    let interval =
        json!({"from": time(5), "until": time(0), "switch": "on", "last_read_at": time(0)});
    let recorded = drive(
        Method::POST,
        "/capture/sources/{id}/coverage",
        id,
        "",
        Some(interval),
    )
    .await;
    assert_eq!(recorded["coverage"], "recorded");
    let range = format!("?from={}&until={}", time(10), time(0));
    let covered = drive(
        Method::GET,
        "/capture/sources/{id}/coverage",
        id,
        &range,
        None,
    )
    .await;
    let states: Vec<&str> = covered["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["not_recorded", "covered"]);
    let list = drive(Method::GET, "/capture/sources", "", "", None).await;
    let entry = |owner: &str, instance: &str| {
        let sources = list["sources"].as_array().unwrap();
        sources
            .iter()
            .find(|s| s["owner"] == owner && s["instance"] == instance)
            .unwrap_or_else(|| panic!("no {owner} {instance} in {list}"))
            .clone()
    };
    assert_eq!(entry("capture", "desk-screen")["state"], "covered");
    let (mac, fresh) = (Some("mac-a"), Some(just_now.as_str()));
    for (channel, device, enabled, state, reason, read) in [
        ("talk", mac, None, "not_recorded", None, Some(old)),
        ("sms", mac, None, "blocked", Some("grant_refused"), None),
        ("messages", mac, Some(true), "covered", None, fresh),
        ("slack", mac, Some(false), "off", None, fresh),
        // Switched on, but its first pass is still to come.
        ("discord", None, Some(true), "not_recorded", None, None),
    ] {
        assert_eq!(
            entry("channels", channel),
            json!({"owner": "channels", "instance": channel, "kind": "periodic", "observes": "messages",
                "device": device, "grade": "external", "enabled": enabled, "state": state, "reason": reason,
                "last_read_at": read})
        );
    }
    assert_eq!(
        entry("talk", "conversations"),
        json!({"owner": "talk", "instance": "conversations", "kind": "submission", "observes": "messages",
            "grade": "owner", "last_keep_at": old})
    );
    let off = drive(
        Method::PATCH,
        "/capture/sources/{id}",
        id,
        "",
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(off["enabled"], false);
    assert_eq!(undriven, Vec::<String>::new());

    let late =
        json!({"items": [{"native_event_id": "e2", "text": "More.", "observed_at": time(1)}]});
    let path = format!("/capture/sources/{id}/originals");
    assert_eq!(
        api.ok(Method::POST, &path, Some(&late)).await["items"][0]["outcome"],
        "off"
    );
    let leaked = json!({"items": [{"native_event_id": "e3", "text": SECRET, "observed_at": time(1), "extra": SECRET}]});
    let (status, answer) = api
        .call(Method::POST, &path, server::OWNER_ADDRESS, Some(&leaked))
        .await;
    assert!(
        status == 400 && !answer.to_string().contains(SECRET),
        "{answer}"
    );

    assert_eq!(rows_elsewhere(&owner).await, before);
    assert!(model.requests().is_empty());
}
