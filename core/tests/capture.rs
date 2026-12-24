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
    // A stream reports at most this long at once, and the reports below are ten minutes long.
    let live = NewSource {
        stall_after_seconds: 10 * 60,
        ..new("desk-screen", Kind::Stream, "screen")
    };
    let source = register(&store, &live).await;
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

    // It sleeps from 80 on and reports the whole time at once after its first read.
    let slept = coverage::check(&source, &report(80, 250, Some(250)), at(250));
    assert!(matches!(slept, Err(CaptureError::Invalid(_))));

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

/// The states of `[from, until)`, and how many observations were dropped in it.
async fn told(store: &Store, source: &Source, from: i64, until: i64) -> (Vec<(i64, State)>, i64) {
    let read = within(store, async |tx| {
        coverage::read(tx, source, at(from), at(until)).await
    })
    .await
    .unwrap();
    let states = coverage::timeline(&read, source.stall_after, at(from), at(until))
        .into_iter()
        .map(|s| ((s.from - at(0)).num_minutes(), s.state))
        .collect();
    (states, read.iter().map(|interval| interval.dropped).sum())
}

async fn switch(store: &Store, source: &Source, enabled: bool, minute: i64) {
    within(store, async |tx| {
        sources::set_enabled(tx, source.id, enabled, at(minute)).await
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_source_registered_as_off_keeps_nothing_from_before_its_first_switch_on() {
    let (_db, store, _owner) = open("capture_first_switch").await;
    let off = NewSource {
        enabled: false,
        ..new("desk-screen", Kind::Stream, "screen")
    };
    let source = register(&store, &off).await;
    switch(&store, &source, true, 10).await;
    let items = [seen("e1", "A window.", 5), seen("e2", "A window.", 11)];
    let kept = stream(&store, &source, &items, 12).await;
    assert_eq!(outcomes(&kept), [Outcome::Off, Outcome::Kept]);
}

#[tokio::test]
async fn time_a_source_was_off_never_reads_as_covered_whatever_it_reports() {
    let (_db, store, owner) = open("capture_switch").await;
    let source = register(&store, &new("notes-reader", Kind::Periodic, "notes")).await;
    // The reader never learns of a switch: each pass claims it was on and read well to its end.
    let pass = async |from: i64, until: i64, items: &[Observation], now: i64| {
        let claimed = report(from, until, Some(until));
        let (kept, recorded) = within(&store, async |tx| {
            writer::periodic(tx, &source, items, &claimed, at(now)).await
        })
        .await
        .unwrap();
        (outcomes(&kept), recorded)
    };
    switch(&store, &source, false, 5).await;
    let items = [seen("e1", "A note.", 2)];
    let first = pass(0, 10, &items, 10).await;
    assert_eq!(first, (vec![Outcome::Off], Recorded::Recorded));
    assert_eq!(pass(10, 20, &[], 20).await.1, Recorded::Recorded);
    let before = (vec![(0, State::Covered), (5, State::Off)], 1);
    assert_eq!(told(&store, &source, 0, 20).await, before);
    let entry = listed(&store, "notes-reader").await;
    assert_eq!(entry.state(at(20)), Some((State::Off, None)));
    // A read it claims for time it was off is no read.
    assert_eq!(entry.latest.unwrap().last_read_at, Some(at(5)));

    switch(&store, &source, true, 25).await;
    // The last report is about time it was off, so it says nothing good about now.
    let entry = listed(&store, "notes-reader").await;
    assert_eq!(entry.state(at(25)), Some((State::Off, None)));
    let retry = pass(0, 10, &items, 26).await;
    assert_eq!(retry, (vec![Outcome::Kept], Recorded::Repeated));
    assert_eq!(pass(10, 20, &[], 26).await.1, Recorded::Repeated);
    assert_eq!(told(&store, &source, 0, 20).await, before);
    assert_eq!(count(&owner, "capture.coverage").await, 2);

    // Two times off and on again inside one pass.
    for (enabled, minute) in [(false, 32), (true, 34), (false, 36), (true, 38)] {
        switch(&store, &source, enabled, minute).await;
    }
    assert_eq!(pass(20, 40, &[], 40).await.1, Recorded::Recorded);
    let spans = [
        (20, State::Off),
        (25, State::Covered),
        (32, State::Off),
        (34, State::Covered),
        (36, State::Off),
        (38, State::Covered),
    ];
    assert_eq!(told(&store, &source, 20, 40).await.0, spans);
    switch(&store, &source, false, 41).await;
    assert_eq!(pass(20, 40, &[], 42).await.1, Recorded::Repeated);
    assert_eq!(told(&store, &source, 20, 40).await.0, spans);
}

#[tokio::test]
async fn what_was_observed_while_a_source_was_off_is_not_kept_after_it_is_on_again() {
    let (_db, store, _owner) = open("capture_seen_off").await;
    let live = register(&store, &new("desk-text", Kind::Stream, "typed_text")).await;
    let reader = register(&store, &new("notes-reader", Kind::Periodic, "notes")).await;
    let import = register(&store, &new("phone-import", Kind::Submission, "import")).await;
    let sources = [&live, &reader, &import];
    // The device's clock is a minute ahead, so this one is kept before the switch it seems to follow.
    let early = [seen("early", "Words.", 5)];
    let kept = stream(&store, &live, &early, 4).await;
    assert_eq!(outcomes(&kept), [Outcome::Kept]);
    for source in sources {
        switch(&store, source, false, 5).await;
    }
    for source in sources {
        switch(&store, source, true, 25).await;
    }

    let span = |event: &str, from: i64, until: i64| Observation {
        observed_until: Some(rfc3339(at(until))),
        ..seen(event, "Words.", from)
    };
    for (item, outcome) in [
        (seen("while off", "Words.", 10), Outcome::Off),
        (span("into off", 2, 6), Outcome::Off),
        (span("out of off", 20, 27), Outcome::Off),
        (span("across off", 2, 28), Outcome::Off),
        (span("up to off", 2, 5), Outcome::Kept),
        (seen("at the switch", "Words.", 25), Outcome::Kept),
        (span("after on", 26, 28), Outcome::Kept),
    ] {
        let name = item.native_event_id.clone();
        let kept = stream(&store, &live, &[item], 30).await;
        assert_eq!(outcomes(&kept), [outcome], "{name}");
    }
    let retry = stream(&store, &live, &early, 30).await;
    assert_eq!(outcomes(&retry), [Outcome::Repeated]);
    assert_eq!(retry[0].original, kept[0].original);

    // A periodic pass counts what was refused, and a retry of the pass does not count it again.
    let items = [seen("n1", "A note.", 10), seen("n2", "A note.", 26)];
    for (now, second, recorded) in [
        (30, Outcome::Kept, Recorded::Recorded),
        (31, Outcome::Repeated, Recorded::Repeated),
    ] {
        let (kept, told) = within(&store, async |tx| {
            writer::periodic(tx, &reader, &items, &report(25, 30, Some(30)), at(now)).await
        })
        .await
        .unwrap();
        assert_eq!(
            (outcomes(&kept), told),
            (vec![Outcome::Off, second], recorded)
        );
    }
    let covered = (vec![(25, State::Covered)], 1);
    assert_eq!(told(&store, &reader, 25, 30).await, covered);

    // The owner hands this over now. Its time only says when it came about.
    let photo = seen("p1", "A photo.", 10);
    let kept = within(&store, async |tx| {
        writer::submission(tx, &import, &photo, at(30)).await
    })
    .await
    .unwrap();
    assert_eq!(kept.outcome, Outcome::Kept);
}

#[tokio::test]
async fn a_quiet_stream_that_was_switched_off_reads_as_off() {
    let (_db, store, _owner) = open("capture_quiet").await;
    let source = register(&store, &new("desk-sound", Kind::Stream, "sound")).await;
    cover(&store, &source, &report(0, 5, Some(5))).await;
    switch(&store, &source, false, 7).await;
    for from in [5, 10] {
        let claimed = report(from, from + 5, Some(from + 5));
        assert_eq!(cover(&store, &source, &claimed).await, Recorded::Recorded);
    }
    assert_eq!(
        told(&store, &source, 0, 15).await.0,
        [(0, State::Covered), (7, State::Off)]
    );
}

#[tokio::test]
async fn two_keeps_of_one_event_at_once_are_one_original() {
    let (_db, store, owner) = open("capture_at_once").await;
    let source = register(&store, &new("desk-text", Kind::Stream, "typed_text")).await;
    let item = [seen("e1", "Same words.", 0)];
    let (written, first_wrote) = tokio::sync::oneshot::channel();
    let first = store.shared(async |tx| {
        let kept = writer::stream(tx, &source, &item, at(1)).await;
        written.send(()).unwrap();
        // Commits only once the other keep waits for this one.
        let waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
            AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
        while !tx.query_one(waiting, &[]).await?.get::<_, bool>(0) {
            tokio::task::yield_now().await;
        }
        Ok(kept)
    });
    let second = async {
        first_wrote.await.unwrap();
        store
            .shared(async |tx| Ok(writer::stream(tx, &source, &item, at(2)).await))
            .await
    };
    let (first, second) = tokio::time::timeout(LIMIT, async { tokio::join!(first, second) })
        .await
        .unwrap();
    let first = first.unwrap().unwrap();
    let second = second.unwrap();
    assert!(second.is_ok(), "the second keep failed: {second:?}");
    let second = second.unwrap();
    assert_eq!(outcomes(&first), [Outcome::Kept]);
    assert_eq!(outcomes(&second), [Outcome::Repeated]);
    assert_eq!(first[0].original, second[0].original);
    assert_eq!(count(&owner, "capture.originals").await, 1);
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

/// One pass from minute 0 to 10 whose program waits, once it runs, until `during` is done.
async fn pass_while(name: &str, store: &Store, during: impl Future<Output = ()>) -> Import {
    let (program, calls) = stand_in(name, "");
    let gate = calls.with_file_name("gate");
    let _ = fs::remove_file(&gate);
    let made = std::process::Command::new("mkfifo").arg(&gate).status();
    assert!(made.unwrap().success());
    let script = format!(
        "#!/bin/sh\ncat '{}'\necho '{}'\n",
        gate.display(),
        summary("s1", 2, 8)
    );
    fs::write(&program, script).unwrap();
    let (opened, runs) = tokio::sync::oneshot::channel();
    // Opening the gate waits for the program to open it too. A thread of its own never holds up a failed test.
    std::thread::spawn(move || {
        let _ = opened.send(fs::OpenOptions::new().write(true).open(gate));
    });
    let import = outside::import(store, &program, LIMIT, "core", at(0), at(10));
    let during = async {
        let gate = runs.await.unwrap().unwrap();
        during.await;
        drop(gate);
    };
    let (import, ()) = tokio::time::timeout(LIMIT, async { tokio::join!(import, during) })
        .await
        .unwrap();
    import.unwrap()
}

#[tokio::test]
async fn an_outside_import_switched_off_while_its_program_runs_keeps_nothing_and_names_the_switch()
{
    for (name, back_on) in [("capture_mid_off", false), ("capture_mid_off_on", true)] {
        let (_db, store, owner) = open(name).await;
        let missing = Path::new("/nonexistent/summaries");
        let off = outside::import(&store, missing, LIMIT, "core", at(-10), at(0)).await;
        assert_eq!(off.unwrap(), Import::Off);
        switch_outside(&store, true, 0).await;
        let during = async {
            switch_outside(&store, false, 11).await;
            if back_on {
                switch_outside(&store, true, 12).await;
            }
        };
        assert_eq!(pass_while(name, &store, during).await, Import::Off);
        assert_eq!(count(&owner, "capture.originals").await, 0);
        let source = listed(&store, outside::INSTANCE).await.source;
        assert_eq!(source.enabled, back_on);
        assert_eq!(
            told(&store, &source, 0, 10).await.0,
            [(0, State::Blocked)],
            "{name}: the source was on for the whole pass"
        );
        let latest = listed(&store, outside::INSTANCE).await.latest.unwrap();
        assert_eq!(latest.blocked.as_deref(), Some("switched_off"));
    }
}

#[tokio::test]
async fn an_outside_pass_reads_as_off_only_for_the_time_its_source_was_off() {
    let (_db, store, _owner) = open("capture_part_off").await;
    let missing = Path::new("/nonexistent/summaries");
    let pass = async |since: i64, now: i64| {
        let import = outside::import(&store, missing, LIMIT, "core", at(since), at(now)).await;
        assert_eq!(import.unwrap(), Import::Off);
    };
    // The pass that registers the source.
    pass(-10, 0).await;
    switch_outside(&store, true, 0).await;
    switch_outside(&store, false, 5).await;
    pass(0, 10).await;
    pass(10, 20).await;
    let source = listed(&store, outside::INSTANCE).await.source;
    assert_eq!(
        told(&store, &source, -10, 20).await.0,
        [(-10, State::Off), (0, State::Blocked), (5, State::Off)]
    );
}

#[tokio::test]
async fn a_refused_summary_is_left_out_and_an_edited_one_counts_once() {
    let (_db, store, owner) = open("capture_outside_refused").await;
    let missing = Path::new("/nonexistent/summaries");
    let off = outside::import(&store, missing, LIMIT, "core", at(-10), at(0)).await;
    assert_eq!(off.unwrap(), Import::Off);
    switch_outside(&store, true, 0).await;
    let blank = summary("blank", 1, 2).replace("Wrote a letter.", " ");
    let unnamed = summary(SECRET, 1, 2);
    let ahead = summary("ahead", 1, 500);
    let backwards = summary("backwards", 5, 2);
    let first = summary("s1", 1, 9);
    let edited = first.replace("a letter", "two letters");
    let pass = async |n: i64, lines: &[&str]| {
        let script = format!("cat <<'END'\n{}\nEND", lines.join("\n"));
        let (program, _) = stand_in("capture_outside_refused", &script);
        let (since, now) = (at(10 * n), at(10 * n + 10));
        outside::import(&store, &program, LIMIT, "core", since, now)
            .await
            .unwrap()
    };
    let read = |import: Import| match import {
        Import::Read(kept) => outcomes(&kept),
        other => panic!("the pass did not read: {other:?}"),
    };
    let refused = [&blank, &unnamed, &ahead, &backwards].map(String::as_str);
    let given = [refused.as_slice(), &[first.as_str()]].concat();
    assert_eq!(read(pass(0, &given).await), [Outcome::Kept]);
    let latest = listed(&store, outside::INSTANCE).await.latest.unwrap();
    assert_eq!((latest.dropped, latest.blocked), (4, None));
    // Output that cannot be parsed fails its own pass and not the next one.
    assert_eq!(
        pass(1, &[first.as_str(), "half"]).await,
        Import::Failed("output_invalid")
    );

    let given = [refused.as_slice(), &[edited.as_str()]].concat();
    assert_eq!(read(pass(2, &given).await), [Outcome::Kept]);
    assert_eq!(count(&owner, "capture.originals").await, 2);
    assert_eq!(listed(&store, outside::INSTANCE).await.originals, 1);
    let counted: String = owner
        .query_one(
            "SELECT p.text FROM capture.counted_originals AS o
             JOIN capture.payloads AS p ON p.sha256 = o.payload_sha256",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(counted, "Wrote two letters.");
}

#[tokio::test]
async fn an_outside_source_registered_as_on_or_in_other_words_still_imports() {
    let (_db, store, _owner) = open("capture_outside_registered").await;
    let theirs = NewSource {
        description: "The words of an earlier release.".to_owned(),
        device: "core".to_owned(),
        stall_after_seconds: 30 * 60,
        ..new(outside::INSTANCE, Kind::Periodic, "screen_summary")
    };
    // The store's clock tells when a source was registered, so this test runs on the real one.
    let source = register(&store, &theirs).await;
    let now = (source.switched_at + TimeDelta::minutes(1)).trunc_subsecs(6);
    let since = now - TimeDelta::minutes(10);
    let (program, calls) = stand_in("capture_outside_registered", "");
    let read = outside::import(&store, &program, LIMIT, "core", since, now).await;
    assert!(
        matches!(&read, Ok(Import::Read(kept)) if kept.is_empty()),
        "the import failed: {read:?}"
    );
    let asked = format!("{} {} none\n", rfc3339(source.switched_at), rfc3339(now));
    assert_eq!(fs::read_to_string(&calls).unwrap(), asked);
}

#[tokio::test]
async fn a_wrong_device_clock_neither_ends_the_count_of_summaries_nor_keeps_the_future() {
    let (_db, store, _owner) = open("capture_clock").await;
    let summaries = new("other-summaries", Kind::Periodic, "screen_summary");
    let summaries = register(&store, &summaries).await;
    let items = [seen("s1", "Wrote a letter.", 0)];
    within(&store, async |tx| {
        writer::periodic(tx, &summaries, &items, &report(0, 1, Some(1)), at(1)).await
    })
    .await
    .unwrap();
    let screen = register(&store, &new("desk-screen", Kind::Stream, "screen")).await;
    let year_1970 = -at(0).timestamp() / 60;
    // The coverage and the observation each name a time of 1970.
    let claimed = report(year_1970, year_1970 + 1, Some(year_1970 + 1));
    cover(&store, &screen, &claimed).await;
    stream(&store, &screen, &[seen("r1", "A window.", year_1970)], 5).await;
    assert_eq!(listed(&store, "other-summaries").await.originals, 1);

    let ahead = [seen("r2", "A window.", 10)];
    let refused = within(&store, async |tx| {
        writer::stream(tx, &screen, &ahead, at(5)).await
    })
    .await;
    assert!(matches!(refused, Err(CaptureError::Invalid(_))));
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
        (off.from, off.until, off.switch, off.blocked.as_deref()),
        (at(33), at(43), Switch::On, Some("switched_off"))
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
    let client = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap();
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
    assert_eq!(kept["enabled"], true);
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
    let answer = api.ok(Method::POST, &path, Some(&late)).await;
    assert_eq!(answer["items"][0]["outcome"], "off");
    assert_eq!(answer["enabled"], false);
    // The device still claims it is on. The answer says it is not, and the timeline does not believe the device.
    let later = rfc3339(DateTime::<Utc>::from(std::time::SystemTime::now()));
    let claimed = json!({"from": time(0), "until": later, "switch": "on", "last_read_at": later});
    let path_of = |query: &str| format!("/capture/sources/{id}/coverage{query}");
    let answer = api.ok(Method::POST, &path_of(""), Some(&claimed)).await;
    assert_eq!(answer, json!({"coverage": "recorded", "enabled": false}));
    let range = format!("?from={}&until={later}", time(0));
    let covered = api.ok(Method::GET, &path_of(&range), None).await;
    let last = covered["segments"].as_array().unwrap().last().unwrap();
    assert_eq!(last["state"], "off");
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
