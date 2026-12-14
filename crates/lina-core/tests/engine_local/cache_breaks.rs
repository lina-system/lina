//! Prompt-cache breaks read from the usage ledger (lina#20). The rows are written as the owner in the shape a turn
//! writes them, so no engine runs.

use std::time::Duration;

use lina_core::settings::{self, SettingsEdit, SettingsWrite};
use lina_core::store::Store;
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::magpie::Magpie;
use super::server::{Core, TOKEN};
use super::support::{self, Database};
use super::{api, client, owner_client, wait_until};

/// Micro US dollars per million tokens: a rewrite of 8192 tokens then costs 30720 micro US dollars.
const PRICE: u64 = 3_750_000;

/// One request of a conversation stream. It reports 8192 reusable tokens for the next request of its stream.
struct Row<'a> {
    agent: &'a str,
    conversation: Uuid,
    at: &'a str,
    read: u64,
    write: u64,
    price: u64,
    events: Value,
    turn: Uuid,
}

impl<'a> Row<'a> {
    /// The stream's first fill, or the request before a break.
    fn first(agent: &'a str, conversation: Uuid, at: &'a str) -> Self {
        Self {
            agent,
            conversation,
            at,
            read: 0,
            write: 8192,
            price: PRICE,
            events: json!([]),
            turn: Uuid::new_v4(),
        }
    }

    fn in_turn(mut self, turn: Uuid) -> Self {
        self.turn = turn;
        self
    }

    fn with(mut self, events: Value) -> Self {
        self.events = events;
        self
    }

    fn priced(mut self, price: u64) -> Self {
        self.price = price;
        self
    }

    /// Writes the row and returns its call id.
    async fn insert(&self, owner: &Client) -> i64 {
        let usage = json!({"prompt_tokens": self.read + self.write, "completion_tokens": 3,
            "total_tokens": self.read + self.write + 3,
            "prompt_tokens_details": {"cached_tokens": self.read, "cache_write_tokens": self.write}});
        let mut evidence = json!({"provider": "provider-one", "eligible_prefix_tokens": 8192,
            "new_suffix_write_tokens": 0, "write_micro_usd_per_mtok": self.price,
            "instance": "5b0d8a52-7c2e-4a6e-9d55-0f4f2b5a9c01"});
        if self.events.as_array().is_some_and(|e| !e.is_empty()) {
            evidence["events"] = self.events.clone();
        }
        owner
            .query_one(
                "INSERT INTO public.model_calls (agent_id, purpose, turn_id, model, usage, started_at, duration_ms,
                     failed, conversation_id, cache_evidence)
                 VALUES ($1, 'turn', $2, 'test-model', $3, $4::text::timestamptz, 10, false, $5, $6)
                 RETURNING call_id",
                &[
                    &self.agent,
                    &self.turn,
                    &usage,
                    &self.at,
                    &self.conversation,
                    &evidence,
                ],
            )
            .await
            .unwrap()
            .get(0)
    }
}

async fn day(core: &Core, date: &str) -> Value {
    let response = client()
        .get(format!("{}/usage/cache-breaks?date={date}", api(core)))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

/// The fields of each break that say which request broke, when and why.
fn found(report: &Value) -> Vec<Value> {
    report["breaks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| json!([b["agent"], b["at"], b["cause"], b["detail"], b["calls"]]))
        .collect()
}

fn agent(db: &Database, id: &str) {
    db.lina_core(&["agent", "set", id, "--model", "test-model"]);
}

/// No core path writes a `memory_reinserted` or a `frozen_plugin_section_restore_failed` event today: these rows stand
/// in for a future producer, and hold what the read makes of the stored shape.
#[tokio::test]
async fn stored_events_without_a_producer_name_their_cause_only_where_they_apply() {
    let db = support::database("engine_local_cache_events");
    agent(&db, "alpha");
    let owner = owner_client(&db).await;
    let conversation = Uuid::new_v4();
    let row = |at| Row::first("alpha", conversation, at);
    row("2026-11-10T10:00:00.000Z").insert(&owner).await;
    let prefix = row("2026-11-10T10:02:00.000Z")
        .with(json!([{"kind": "memory_reinserted", "location": "prefix", "at": "2026-11-10T10:01:00.000Z"}]))
        .insert(&owner)
        .await;
    let restore = row("2026-11-10T10:04:00.000Z")
        .with(json!([{"kind": "frozen_plugin_section_restore_failed", "at": "2026-11-10T10:03:00.000Z"}]))
        .insert(&owner)
        .await;
    let tail = row("2026-11-10T10:06:00.000Z")
        .with(json!([{"kind": "memory_reinserted", "location": "tail", "at": "2026-11-10T10:05:00.000Z"}]))
        .insert(&owner)
        .await;

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let report = day(&core, "2026-11-10").await;
    assert_eq!(
        found(&report),
        [
            json!([
                "alpha",
                "2026-11-10T10:02:00.000Z",
                "memory_reinjection",
                null,
                [prefix]
            ]),
            json!([
                "alpha",
                "2026-11-10T10:04:00.000Z",
                "other",
                "frozen_plugin_section_restore_failed",
                [restore]
            ]),
            json!([
                "alpha",
                "2026-11-10T10:06:00.000Z",
                "other",
                "unknown",
                [tail]
            ]),
        ],
        "{report}"
    );
}

#[tokio::test]
async fn a_day_is_the_persons_local_day_and_looks_back_for_the_request_before_it() {
    let db = support::database("engine_local_cache_midnight");
    agent(&db, "alpha");
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let owner = owner_client(&db).await;
    owner
        .execute(
            "UPDATE world.agents SET timezone = 'Asia/Seoul' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    let row = |at| Row::first("alpha", conversation, at);
    // Midnight in Seoul is 15:00 UTC.
    row("2026-11-10T14:59:00.000Z").insert(&owner).await;
    let last = row("2026-11-10T14:59:59.999Z").insert(&owner).await;
    let first = row("2026-11-10T15:00:00.000Z").insert(&owner).await;

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let before = day(&core, "2026-11-10").await;
    assert_eq!(before["zone"], "Asia/Seoul");
    assert_eq!(
        found(&before),
        [json!([
            "alpha",
            "2026-11-10T14:59:59.999Z",
            "other",
            "unknown",
            [last]
        ])],
        "{before}"
    );
    let after = day(&core, "2026-11-11").await;
    assert_eq!(
        found(&after),
        [json!([
            "alpha",
            "2026-11-10T15:00:00.000Z",
            "other",
            "unknown",
            [first]
        ])],
        "{after}"
    );
}

/// One turn that rewrote its prefix on both sides of midnight is one break of the day it first rewrote, with both
/// rewrites in it, and no break of the next day.
#[tokio::test]
async fn a_turn_across_midnight_is_one_break_of_the_day_it_began_breaking() {
    let db = support::database("engine_local_cache_turn_midnight");
    agent(&db, "alpha");
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let owner = owner_client(&db).await;
    owner
        .execute(
            "UPDATE world.agents SET timezone = 'Asia/Seoul' WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let row = |at| Row::first("alpha", conversation, at);
    // Midnight in Seoul is 15:00 UTC.
    row("2026-11-10T14:58:00.000Z").insert(&owner).await;
    let before = row("2026-11-10T14:59:00.000Z")
        .in_turn(turn)
        .insert(&owner)
        .await;
    let after = row("2026-11-10T15:01:00.000Z")
        .in_turn(turn)
        .insert(&owner)
        .await;

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let first = day(&core, "2026-11-10").await;
    assert_eq!(
        found(&first),
        [json!([
            "alpha",
            "2026-11-10T14:59:00.000Z",
            "other",
            "unknown",
            [before, after]
        ])],
        "{first}"
    );
    assert_eq!(first["breaks"][0]["rewriteTokens"], 16_384, "{first}");
    assert_eq!(first["breaks"][0]["rewriteMicroUsd"], 61_440, "{first}");
    let next = day(&core, "2026-11-11").await;
    assert_eq!(found(&next), Vec::<Value>::new(), "{next}");
    assert_eq!(next["knownMicroUsd"], 0, "{next}");
}

#[tokio::test]
async fn one_agents_event_never_explains_another_agents_break() {
    let db = support::database("engine_local_cache_scope");
    agent(&db, "alpha");
    agent(&db, "beta");
    let owner = owner_client(&db).await;
    // The same conversation id and interleaved times: only the agent tells the two streams apart.
    let conversation = Uuid::new_v4();
    Row::first("alpha", conversation, "2026-11-10T10:00:00.000Z")
        .insert(&owner)
        .await;
    Row::first("beta", conversation, "2026-11-10T10:00:01.000Z")
        .insert(&owner)
        .await;
    let compacted = Row::first("alpha", conversation, "2026-11-10T10:02:00.000Z")
        .with(json!([{"kind": "compaction_committed", "at": "2026-11-10T10:01:00.000Z"}]))
        .insert(&owner)
        .await;
    let other = Row::first("beta", conversation, "2026-11-10T10:02:01.000Z")
        .insert(&owner)
        .await;

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let report = day(&core, "2026-11-10").await;
    assert_eq!(
        found(&report),
        [
            json!([
                "alpha",
                "2026-11-10T10:02:00.000Z",
                "compaction",
                null,
                [compacted]
            ]),
            json!([
                "beta",
                "2026-11-10T10:02:01.000Z",
                "other",
                "unknown",
                [other]
            ]),
        ],
        "{report}"
    );
    assert_eq!(report["knownMicroUsd"], 61_440, "{report}");
}

/// A database whose person is at about noon of their local day, so rows of the last minutes are all of today, and
/// that day.
async fn alerting(name: &str) -> (Database, Client, String) {
    let db = support::database(name);
    agent(&db, "alpha");
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let owner = owner_client(&db).await;
    // An `Etc/GMT` name has the opposite sign of its offset: `Etc/GMT-9` is nine hours ahead of UTC.
    let row = owner
        .query_one(
            "UPDATE world.agents SET timezone = 'Etc/GMT' || to_char(
                 extract(hour FROM now() AT TIME ZONE 'UTC')::int - 12, 'FMSG990')
             WHERE agent_id = 'alpha'
             RETURNING to_char(now() AT TIME ZONE timezone, 'YYYY-MM-DD')",
            &[],
        )
        .await
        .unwrap();
    (db, owner, row.get(0))
}

async fn alert_setting(db: &Database, enabled: bool) {
    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let patch = json!({"cache_break_alert": {"enabled": enabled, "threshold_micro_usd": 16_000}});
    let edit = SettingsEdit::Patch(&patch);
    let written = store
        .shared(async |tx| {
            // The etag also covers the person record, so the refusal of a blank one is where to read it.
            let refused = settings::settings_write(tx, "", edit, &by, false).await?;
            let SettingsWrite::Stale { etag, .. } = refused else {
                panic!("a blank etag was accepted");
            };
            settings::settings_write(tx, &etag, edit, &by, false).await
        })
        .await
        .unwrap();
    assert!(matches!(written, SettingsWrite::Written { .. }));
}

/// A stream of today with one break for each price, each a second after the one before, `minutes` ago.
async fn breaks_today(owner: &Client, minutes: i32, prices: &[u64]) {
    let conversation = Uuid::new_v4();
    for (i, price) in std::iter::once(&PRICE).chain(prices).enumerate() {
        let at: String = owner
            .query_one(
                "SELECT (now() - make_interval(mins => $1) + make_interval(secs => $2))::text",
                &[&minutes, &f64::from(u32::try_from(i).unwrap())],
            )
            .await
            .unwrap()
            .get(0);
        Row::first("alpha", conversation, &at)
            .priced(*price)
            .insert(owner)
            .await;
    }
}

async fn alerts(owner: &Client) -> Vec<(String, String, String, String)> {
    owner
        .query(
            "SELECT once_key, agent, kind, purpose FROM public.outgoing
             WHERE once_key LIKE 'cache-break:%' ORDER BY created_at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

async fn alerted(owner: &Client) -> Vec<(String, String, String, String)> {
    wait_until("no cache-break alert was recorded", async || {
        Some(alerts(owner).await).filter(|a| !a.is_empty())
    })
    .await
}

/// The core checks the alert as it starts and then once a minute. A test that expects no alert waits this long for
/// the first check, and then shows with a restart that the same database does raise one once it should.
async fn quiet(owner: &Client) {
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(alerts(owner).await, []);
}

fn once(day: &str) -> Vec<(String, String, String, String)> {
    vec![(
        format!("cache-break:owner:{day}"),
        "alpha".into(),
        "monitor".into(),
        "answer".into(),
    )]
}

#[tokio::test]
async fn the_days_alert_is_sent_once_however_often_the_core_restarts() {
    let (db, owner, day) = alerting("engine_local_cache_alert").await;
    alert_setting(&db, true).await;
    // 10240 micro US dollars each: only the two together pass 16000.
    breaks_today(&owner, 10, &[1_250_000, 1_250_000]).await;
    let magpie = Magpie::start(Vec::new());

    let core = Core::start(&db, &magpie);
    assert_eq!(alerted(&owner).await, once(&day));
    drop(core);

    breaks_today(&owner, 5, &[PRICE]).await;
    let _core = Core::start(&db, &magpie);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(alerts(&owner).await, once(&day));
}

/// A turn held for two days, an approval it waited on for one, rewrote its prefix two days ago and again today. Its
/// break is not today's, but today's rewrite counts in today's cost.
#[tokio::test]
async fn todays_rewrite_of_a_turn_that_began_breaking_days_before_counts_toward_todays_alert() {
    let (db, owner, today) = alerting("engine_local_cache_alert_held_turn").await;
    alert_setting(&db, true).await;
    let ago = async |interval: &str| -> String {
        owner
            .query_one(
                &format!("SELECT (now() - interval '{interval}')::text"),
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };
    let (fill, first, again) = (
        ago("2 days 1 minute").await,
        ago("2 days").await,
        ago("10 minutes").await,
    );
    let conversation = Uuid::new_v4();
    let turn = Uuid::new_v4();
    Row::first("alpha", conversation, &fill)
        .insert(&owner)
        .await;
    Row::first("alpha", conversation, &first)
        .in_turn(turn)
        .insert(&owner)
        .await;
    // Today's rewrite alone costs 30720 micro US dollars, past 16000.
    Row::first("alpha", conversation, &again)
        .in_turn(turn)
        .insert(&owner)
        .await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    let report = day(&core, &today).await;
    assert_eq!(found(&report), Vec::<Value>::new(), "{report}");
    assert_eq!(alerted(&owner).await, once(&today));
}

#[tokio::test]
async fn an_alert_that_is_off_sends_nothing() {
    let (db, owner, day) = alerting("engine_local_cache_alert_off").await;
    alert_setting(&db, false).await;
    breaks_today(&owner, 10, &[PRICE]).await;
    let magpie = Magpie::start(Vec::new());

    let core = Core::start(&db, &magpie);
    quiet(&owner).await;
    drop(core);

    alert_setting(&db, true).await;
    let _core = Core::start(&db, &magpie);
    assert_eq!(alerted(&owner).await, once(&day));
}

#[tokio::test]
async fn a_cost_at_the_threshold_sends_nothing_and_one_picodollar_token_more_does() {
    let (db, owner, day) = alerting("engine_local_cache_alert_at").await;
    alert_setting(&db, true).await;
    // 8192 tokens at each of these two prices are 16000 micro US dollars exactly.
    breaks_today(&owner, 10, &[976_562, 976_563]).await;
    let magpie = Magpie::start(Vec::new());

    let core = Core::start(&db, &magpie);
    quiet(&owner).await;
    drop(core);

    breaks_today(&owner, 5, &[1]).await;
    let _core = Core::start(&db, &magpie);
    assert_eq!(alerted(&owner).await, once(&day));
}
