//! Settings revisions and ETag-guarded merge/rollback writes.

mod check;
pub(crate) mod switches;

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::PathBuf;
use std::time::SystemTime;

use chrono::{DateTime, Datelike as _, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::events;
use crate::goals::spend::Caps;
use crate::goals::{Person, person};
use crate::store::{StoreError, Transaction};
use check::check;

pub(crate) const BUILT_IN_RUNNER: &str = crate::goals::node_tools::ENGINE;
pub(crate) const PRIOR_RUNNER: &str = "claude";

const REVISION: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings FROM public.settings WHERE rev = $1";
/// An older core can still write the retired `dnd` key, and older revisions keep it. The store's one rule for it
/// (migration `_notification_switch`) applies wherever such settings would come into force.
const NEWEST: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, public.settings_without_dnd(settings, now())
    FROM public.settings ORDER BY rev DESC LIMIT 1";
const PREVIOUS: &str = "SELECT public.settings_without_dnd(settings, now())
    FROM public.settings WHERE rev < $1 ORDER BY rev DESC LIMIT 1";
const DAY_START_REVISIONS: &str = "WITH recent AS (
        SELECT rev, at, settings FROM public.settings WHERE at >= $1::timestamptz
    ), prior AS (
        SELECT rev, at, settings FROM public.settings WHERE at < $1::timestamptz ORDER BY rev DESC LIMIT 1
    )
    SELECT rev, at, settings FROM recent
    UNION ALL
    SELECT rev, at, settings FROM prior
    ORDER BY rev DESC";
const INSERT: &str = "INSERT INTO public.settings (rev, by, base, settings, changes, rollback_of)
    VALUES ($1, $2, $3, $4, $5, $6)
    RETURNING rev, extract(epoch FROM at)::float8, by, base, settings";
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('settings', $1, $2)";
const HISTORY: &str = "SELECT jsonb_strip_nulls(jsonb_build_object(
        'rev', 'r' || rev, 'at', extract(epoch FROM at)::float8, 'by', by, 'base', 'r' || base,
        'changes', changes, 'rollback_of', 'r' || rollback_of))
    FROM public.settings ORDER BY rev DESC LIMIT $1";

const CHANGED_SINCE: &str = "SELECT EXISTS (SELECT 1 FROM public.settings
    WHERE coalesce((by ->> 'ordered_at')::timestamptz, at) > $2 AND changes @> jsonb_build_array(jsonb_build_object('path', $1::text)))
    OR EXISTS (SELECT 1 FROM public.events WHERE source = 'settings' AND kind = 'ordered' AND id = $1 AND at > $2)";
/// An order that found its setting as it wants it. `at` is the order's own time. `events::stream` sends it to no client.
const ORDERED: &str =
    "INSERT INTO public.events (source, kind, id, at) VALUES ('settings', 'ordered', $1, $2)";

pub struct SettingsRevision {
    pub rev: i32,
    pub at: Option<f64>,
    pub by: Option<Value>,
    pub base: Option<i32>,
    pub settings: Value,
}

impl SettingsRevision {
    fn start() -> Self {
        Self {
            rev: 0,
            at: None,
            by: None,
            base: None,
            settings: Value::Object(Map::new()),
        }
    }

    fn from_row(row: &Row) -> Self {
        Self {
            rev: row.get(0),
            at: row.get(1),
            by: row.get(2),
            base: row.get(3),
            settings: row.get(4),
        }
    }

    pub fn etag(&self) -> String {
        self.etag_with(&Person::default(), false)
    }

    pub fn etag_with(&self, person: &Person, picture: bool) -> String {
        self.etag_with_responsibilities(person, picture, &[])
    }

    pub fn etag_with_responsibilities(
        &self,
        person: &Person,
        picture: bool,
        responsibilities: &[crate::world::responsibilities::AreaView],
    ) -> String {
        let mut hasher = DefaultHasher::new();
        self.settings.to_string().hash(&mut hasher);
        let Person {
            lina_agent,
            watch_agent,
            name,
            ..
        } = person;
        if lina_agent.is_some() || watch_agent.is_some() || name.is_some() || picture {
            lina_agent.hash(&mut hasher);
            name.hash(&mut hasher);
            picture.hash(&mut hasher);
            watch_agent.hash(&mut hasher);
        }
        if !responsibilities.is_empty() {
            crate::world::responsibilities::areas_hash(responsibilities).hash(&mut hasher);
        }
        format!("\"r{}-{:016x}\"", self.rev, hasher.finish())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub(crate) model: String,
    pub(crate) reasoning_effort: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelReaderConfig {
    pub item: String,
    pub field: Option<String>,
    pub account: Option<String>,
}

pub(crate) fn is_calendar_id(id: &str) -> bool {
    !id.is_empty()
        && !id.eq_ignore_ascii_case("primary")
        && !matches!(id, "." | ".." | "events")
        && !id.contains(['/', '\\'])
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelReadersConfig {
    pub calendar: Option<ChannelReaderConfig>,
    pub discord: Option<ChannelReaderConfig>,
    pub mail: Option<ChannelReaderConfig>,
    pub slack: Option<ChannelReaderConfig>,
}

#[derive(Clone, Copy)]
pub enum SettingsEdit<'a> {
    Patch(&'a Value),
    ModelUses(&'a Value),
    /// Whether an approval needs a passkey (lina#84). The caller has checked that it may change.
    PasskeyApprovals(bool),
    Rollback,
}

pub enum SettingsWrite {
    Written {
        revision: SettingsRevision,
        changes: Vec<Value>,
        etag: String,
    },
    Stale {
        revision: SettingsRevision,
        etag: String,
    },
    Invalid(Vec<(String, String)>),
}

pub async fn settings_revision(
    tx: &Transaction<'_>,
    rev: Option<i32>,
) -> Result<Option<SettingsRevision>, StoreError> {
    match rev {
        Some(0) => Ok(Some(SettingsRevision::start())),
        Some(rev) => Ok(tx
            .query_opt(REVISION, &[&rev])
            .await?
            .as_ref()
            .map(SettingsRevision::from_row)),
        None => newest(tx).await.map(Some),
    }
}

async fn newest(tx: &Transaction<'_>) -> Result<SettingsRevision, StoreError> {
    Ok(tx
        .query_opt(NEWEST, &[])
        .await?
        .as_ref()
        .map_or_else(SettingsRevision::start, SettingsRevision::from_row))
}

pub(crate) async fn goal_model(tx: &Transaction<'_>) -> Result<Option<ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let goal = &current.settings["model_uses"]["goal"];
    Ok(serde_json::from_value(goal.clone()).ok())
}

/// The model that answers the judge's decision points. With no row, every point uses its default.
pub(crate) async fn judge_model(tx: &Transaction<'_>) -> Result<Option<ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let judge = &current.settings["model_uses"]["judge"];
    Ok(serde_json::from_value(judge.clone()).ok())
}

/// The model that appraises what an agent lived through. With no row, only recorded facts and time move how it feels.
pub(crate) async fn appraisal_model(
    tx: &Transaction<'_>,
) -> Result<Option<ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let appraisal = &current.settings["model_uses"]["appraisal"];
    Ok(serde_json::from_value(appraisal.clone()).ok())
}

pub(crate) async fn subagent_models(
    tx: &Transaction<'_>,
) -> Result<BTreeMap<String, ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let sizes = &current.settings["model_uses"]["subagent"];
    Ok(serde_json::from_value(sizes.clone()).unwrap_or_default())
}

/// Whether an approval needs a passkey (lina#84): off unless the owner turned it on.
pub(crate) async fn passkey_approvals(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    let current = newest(tx).await?;
    Ok(current.settings["approvals"]["passkey"] == json!(true))
}

/// Turns the passkey check off from the server, the way back when every passkey is lost.
pub async fn passkey_approvals_off(
    tx: &Transaction<'_>,
    by: &Value,
) -> Result<SettingsWrite, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let current = newest(tx).await?;
    let areas = crate::world::responsibilities::list_areas(tx).await?;
    let expect = current.etag_with_responsibilities(&person(tx).await?, false, &areas);
    settings_write(
        tx,
        &expect,
        SettingsEdit::PasskeyApprovals(false),
        by,
        false,
    )
    .await
}

/// The optional daily alert on prompt-cache breaks (lina#20): off unless the person turns it on, and then sent once a
/// day when the day's known rewrite cost passes the threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CacheBreakAlert {
    pub enabled: bool,
    pub threshold_micro_usd: u64,
}

impl Default for CacheBreakAlert {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_micro_usd: 16_000,
        }
    }
}

pub async fn cache_break_alert(tx: &Transaction<'_>) -> Result<CacheBreakAlert, StoreError> {
    let current = newest(tx).await?;
    Ok(serde_json::from_value(current.settings["cache_break_alert"].clone()).unwrap_or_default())
}

/// Reads the owner's day-start hour (`0..=23`) from a settings JSON object, defaulting to midnight (`0`).
pub fn day_start_hour_from(settings: &Value) -> u8 {
    day_start_hour_for(settings, crate::day::OWNER_PERSON)
}

/// Reads a specific person's day-start hour (`0..=23`) from a settings JSON object.
/// Only `"owner"` falls back to top-level `day_start_hour`; other people default to midnight (`0`)
/// so one person's hour never changes another's day.
pub fn day_start_hour_for(settings: &Value, person_id: &str) -> u8 {
    let valid = |v: &Value| {
        v.as_u64()
            .filter(|&h| h < 24)
            .and_then(|h| u8::try_from(h).ok())
    };
    if let Some(hour) = settings
        .get("day_start_hours")
        .and_then(Value::as_object)
        .and_then(|map| map.get(person_id))
        .and_then(valid)
    {
        return hour;
    }
    if person_id == crate::day::OWNER_PERSON
        && let Some(hour) = settings.get("day_start_hour").and_then(valid)
    {
        return hour;
    }
    crate::day::DEFAULT_DAY_START_HOUR
}

/// Local hour (`0..=23`) when the owner's day begins; midnight (`0`) when unset.
pub async fn day_start_hour(tx: &Transaction<'_>) -> Result<u8, StoreError> {
    day_start_hour_for_person(tx, crate::day::OWNER_PERSON).await
}

/// Local hour (`0..=23`) when `person_id`'s day begins; midnight (`0`) when unset.
pub async fn day_start_hour_for_person(
    tx: &Transaction<'_>,
    person_id: &str,
) -> Result<u8, StoreError> {
    let current = newest(tx).await?;
    Ok(day_start_hour_for(&current.settings, person_id))
}

/// Computes `(day_start, month_start)` for spending caps, preserving consumed daily allowance
/// when `day_start_hour` moves later during the active `person_day` (e.g. `00:00 -> 06:00` at noon).
/// Computes `(day_start, month_start)` for spending caps, preserving consumed daily and monthly
/// allowance when `day_start_hour` moves later during the active day or month.
pub async fn spend_period_starts(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: Tz,
) -> Result<(DateTime<Utc>, DateTime<Utc>), StoreError> {
    let current_hour = day_start_hour(tx).await?;
    let (_, _, naive_month_start) = crate::day::period_starts(now, zone, current_hour);
    let revs = day_start_revisions(tx, naive_month_start - chrono::Duration::days(1)).await?;
    Ok(effective_spend_period_starts(
        now,
        zone,
        current_hour,
        &revs,
    ))
}

/// Active accounting window for memory extraction calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractionDayWindow {
    pub day: String,
    pub window_start: SystemTime,
    pub next_start: SystemTime,
    pub legacy_carried: bool,
}

/// Computes the active memory extraction window, carrying consumed calls across mid-window
/// `day_start_hour` changes while keeping the next rollover's counter separate from carried usage.
pub async fn extraction_day_window(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: Tz,
) -> Result<ExtractionDayWindow, StoreError> {
    let current_hour = day_start_hour(tx).await?;
    let today = crate::day::person_day(now, zone, current_hour);
    let (naive_day_start, next_start) = crate::day::day_bounds(today, zone, current_hour);
    let revs = day_start_revisions(tx, naive_day_start - chrono::Duration::days(1)).await?;
    let (window_start, legacy_carried) =
        effective_extraction_window(now, zone, current_hour, &revs);
    Ok(ExtractionDayWindow {
        day: today.to_string(),
        window_start: crate::day::to_sys(window_start),
        next_start: crate::day::to_sys(next_start),
        legacy_carried,
    })
}

async fn day_start_revisions(
    tx: &Transaction<'_>,
    since: DateTime<Utc>,
) -> Result<Vec<(i32, DateTime<Utc>, u8)>, StoreError> {
    let lookback = crate::day::to_sys(since);
    let rows = tx.query(DAY_START_REVISIONS, &[&lookback]).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let rev: i32 = row.get(0);
            let at: SystemTime = row.get(1);
            let settings: Value = row.get(2);
            (
                rev,
                DateTime::<Utc>::from(at),
                day_start_hour_from(&settings),
            )
        })
        .collect())
}

/// Pure helper pulling the active day and month lower bounds back across any `day_start_hour`
/// revisions (newest-first `(rev, at, owner_hour)`) so already-settled daily, monthly, and standing
/// spending is never discarded when the start hour moves later.
pub fn effective_spend_period_starts(
    now: DateTime<Utc>,
    zone: Tz,
    current_hour: u8,
    revs_desc: &[(i32, DateTime<Utc>, u8)],
) -> (DateTime<Utc>, DateTime<Utc>) {
    let today = crate::day::person_day(now, zone, current_hour);
    let current_month = (today.year(), today.month());
    let first_of_month =
        NaiveDate::from_ymd_opt(today.year(), today.month(), 1).expect("first of month exists");
    let (mut day_start, _, mut month_start) = crate::day::period_starts(now, zone, current_hour);
    let revs: Vec<_> = revs_desc
        .iter()
        .copied()
        .filter(|(_, at, _)| *at <= now)
        .collect();
    let mut apply = |rev_at: DateTime<Utc>, prev_hour: u8| {
        if rev_at < month_start {
            return;
        }
        let prev_day = crate::day::person_day(rev_at, zone, prev_hour);
        if rev_at >= day_start && prev_day == today {
            let prev_start = crate::day::day_start(today, zone, prev_hour);
            if prev_start < day_start {
                day_start = prev_start;
            }
        }
        if (prev_day.year(), prev_day.month()) == current_month {
            let prev_month_start = crate::day::day_start(first_of_month, zone, prev_hour);
            if prev_month_start < month_start {
                month_start = prev_month_start;
            }
        }
    };
    for pair in revs.windows(2) {
        apply(pair[0].1, pair[1].2);
    }
    if let Some((1, first_at, _)) = revs.last() {
        apply(*first_at, crate::day::DEFAULT_DAY_START_HOUR);
    }
    (day_start, month_start.min(day_start))
}

/// Computes `(window_start, legacy_carried)` for memory extraction calls.
/// `window_start` pulls back across any same-day `day_start_hour` increase so calls already made
/// stay counted in the active window; `legacy_carried` is true when an earlier revision on the
/// same `today` date already ran before `day_start` (e.g. `0 -> 6` at `02:00` once `06:00` arrives),
/// so `memory.extraction_calls` rows from the prior window never block the new rollover.
pub fn effective_extraction_window(
    now: DateTime<Utc>,
    zone: Tz,
    current_hour: u8,
    revs_desc: &[(i32, DateTime<Utc>, u8)],
) -> (DateTime<Utc>, bool) {
    let today = crate::day::person_day(now, zone, current_hour);
    let naive_day_start = crate::day::day_start(today, zone, current_hour);
    let (window_start, _) = effective_spend_period_starts(now, zone, current_hour, revs_desc);
    let revs: Vec<_> = revs_desc
        .iter()
        .copied()
        .filter(|(_, at, _)| *at <= now)
        .collect();
    let mut legacy_carried = false;
    let mut check = |rev_at: DateTime<Utc>, prev_hour: u8| {
        if rev_at < naive_day_start && crate::day::person_day(rev_at, zone, prev_hour) == today {
            legacy_carried = true;
        }
    };
    for pair in revs.windows(2) {
        check(pair[0].1, pair[1].2);
    }
    if let Some((1, first_at, _)) = revs.last() {
        check(*first_at, crate::day::DEFAULT_DAY_START_HOUR);
    }
    (window_start, legacy_carried)
}

/// Writes the owner's `day_start_hour` (`0..=23`, or `None` to reset to midnight) to `public.settings`.
pub async fn write_day_start_hour(
    tx: &Transaction<'_>,
    hour: Option<u8>,
    by: &Value,
) -> Result<SettingsWrite, StoreError> {
    write_day_start_hour_for(tx, crate::day::OWNER_PERSON, hour, by).await
}

/// Writes `person_id`'s day-start hour (`0..=23`, or `None` to reset to midnight) to `public.settings`.
pub async fn write_day_start_hour_for(
    tx: &Transaction<'_>,
    person_id: &str,
    hour: Option<u8>,
    by: &Value,
) -> Result<SettingsWrite, StoreError> {
    let current = newest(tx).await?;
    let value = hour.map_or(Value::Null, |h| json!(h));
    let patch = if person_id == crate::day::OWNER_PERSON {
        // Clear any redundant per-person owner entry so top-level `day_start_hour` is the single value for owner.
        if current.settings.pointer("/day_start_hours/owner").is_some() {
            json!({ "day_start_hour": value, "day_start_hours": { "owner": Value::Null } })
        } else {
            json!({ "day_start_hour": value })
        }
    } else {
        json!({ "day_start_hours": { person_id: value } })
    };
    settings_patch(tx, &patch, by).await
}

/// The schedules `backup.schedule` takes. A backup is kept by its day, so none is shorter.
pub(crate) const BACKUP_SCHEDULES: &[&str] = &["daily", "weekly"];
/// The owner's recorded defaults (lina#587): a daily backup kept for 30 days, once a target is set.
pub const BACKUP_KEEP_DAYS: i64 = 30;
/// When the target in force was set: the first revision after the last one that named another one, or none.
const BACKUP_SINCE: &str = "SELECT min(at) FROM public.settings WHERE rev > coalesce((
        SELECT max(rev) FROM public.settings WHERE settings #>> '{backup,target}' IS DISTINCT FROM $1), 0)";

/// The backups the core takes by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupPlan {
    pub target: PathBuf,
    pub every: chrono::Duration,
    pub keep_days: i64,
    pub since: DateTime<Utc>,
}

/// The backup plan in force, or `None` while no target is set, as on a new install.
pub async fn backup(tx: &Transaction<'_>) -> Result<Option<BackupPlan>, StoreError> {
    let current = newest(tx).await?;
    let set = &current.settings["backup"];
    let Some(target) = set["target"].as_str() else {
        return Ok(None);
    };
    let since: SystemTime = tx.query_one(BACKUP_SINCE, &[&target]).await?.get(0);
    Ok(Some(BackupPlan {
        target: PathBuf::from(target),
        every: chrono::Duration::days(if set["schedule"] == "weekly" { 7 } else { 1 }),
        keep_days: set["keep_days"].as_i64().unwrap_or(BACKUP_KEEP_DAYS),
        since: since.into(),
    }))
}

/// Writes `patch` over whatever the settings are now, for a command that read nothing first.
pub async fn settings_patch(
    tx: &Transaction<'_>,
    patch: &Value,
    by: &Value,
) -> Result<SettingsWrite, StoreError> {
    let current = newest(tx).await?;
    let current_person = person(tx).await?;
    let areas = crate::world::responsibilities::list_areas(tx).await?;
    let expect = current.etag_with_responsibilities(&current_person, false, &areas);
    settings_write(tx, &expect, SettingsEdit::Patch(patch), by, false).await
}

/// Writes the limits of a caps card an owner device approved, or returns why the settings refuse them. Every other
/// change of them is an owner's `PATCH /settings`.
pub(crate) async fn write_spending(
    tx: &Transaction<'_>,
    caps: &Caps,
    by: &Value,
) -> Result<Result<(), Vec<(String, String)>>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(
        match settings_patch(tx, &json!({ "spending": caps }), by).await? {
            SettingsWrite::Written { .. } => Ok(()),
            SettingsWrite::Invalid(faults) => Err(faults),
            SettingsWrite::Stale { .. } => unreachable!("the lock is held since the ETag was read"),
        },
    )
}

pub async fn channel_readers(
    tx: &Transaction<'_>,
) -> Result<(i32, BTreeMap<String, bool>, ChannelReadersConfig), StoreError> {
    let current = newest(tx).await?;
    let channels = serde_json::from_value(current.settings["channels"].clone()).unwrap_or_default();
    let readers =
        serde_json::from_value(current.settings["channel_readers"].clone()).unwrap_or_default();
    Ok((current.rev, channels, readers))
}

pub async fn intake_config(
    tx: &Transaction<'_>,
) -> Result<crate::intake::IntakeConfig, StoreError> {
    let current = newest(tx).await?;
    let raw = &current.settings["intake"];
    if raw.is_null() {
        return Ok(crate::intake::IntakeConfig::default());
    }
    Ok(serde_json::from_value(raw.clone()).unwrap_or_default())
}

pub async fn settings_history(tx: &Transaction<'_>, limit: i64) -> Result<Vec<Value>, StoreError> {
    Ok(tx
        .query(HISTORY, &[&limit])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// Keeps the time of an order that changed nothing: it is still the person's last word on the setting at `path`.
pub(crate) async fn keep_order(
    tx: &Transaction<'_>,
    path: &str,
    ordered_at: SystemTime,
) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    tx.execute(ORDERED, &[&path, &ordered_at]).await?;
    Ok(())
}

/// Whether anything after `since` settled the setting at `path`: a revision that changed it, or an order that found it
/// as it is ([`keep_order`]). A revision that carries out an order from chat counts from when the person gave it
/// (`by.ordered_at`), so a correction sent before it was carried out is newer. It waits for a write in progress, and no
/// other write lands before this transaction ends.
pub(crate) async fn settled_since(
    tx: &Transaction<'_>,
    path: &str,
    since: SystemTime,
) -> Result<bool, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(tx.query_one(CHANGED_SINCE, &[&path, &since]).await?.get(0))
}

/// The author of a revision that a migration appends.
pub(crate) fn upgrade() -> Value {
    json!({"kind": "cli", "principal": "lina-core", "device": "migrate"})
}

pub async fn settings_write(
    tx: &Transaction<'_>,
    expect: &str,
    edit: SettingsEdit<'_>,
    by: &Value,
    picture: bool,
) -> Result<SettingsWrite, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let newest = newest(tx).await?;
    let person = person(tx).await?;
    let areas = crate::world::responsibilities::list_areas(tx).await?;
    let etag = newest.etag_with_responsibilities(&person, picture, &areas);
    if expect != etag {
        return Ok(SettingsWrite::Stale {
            revision: newest,
            etag,
        });
    }
    let mut by = by.clone();
    let (settings, rollback_of, kind) = match edit {
        SettingsEdit::Patch(patch) => {
            if patch.get("model_uses").is_some() {
                return Ok(SettingsWrite::Invalid(vec![(
                    "model_uses".into(),
                    "use PATCH /settings/models/uses to change model choices".into(),
                )]));
            }
            if patch.get("approvals").is_some() {
                return Ok(SettingsWrite::Invalid(vec![(
                    "approvals".into(),
                    "use PUT /settings/approvals/passkey to change the passkey check".into(),
                )]));
            }
            let mut settings = newest.settings.clone();
            merge(&mut settings, patch);
            (settings, None, "revised")
        }
        SettingsEdit::ModelUses(patch) => {
            let mut settings = newest.settings.clone();
            let uses = &mut settings["model_uses"];
            merge(uses, patch);
            if uses["subagent"].as_object().is_some_and(Map::is_empty) {
                uses.as_object_mut().unwrap().shift_remove("subagent");
            }
            if uses.as_object().is_some_and(Map::is_empty) {
                settings.as_object_mut().unwrap().shift_remove("model_uses");
            }
            (settings, None, "revised")
        }
        SettingsEdit::PasskeyApprovals(on) => {
            let approvals = if on {
                json!({"passkey": true})
            } else {
                Value::Null
            };
            let mut settings = newest.settings.clone();
            merge(&mut settings, &json!({ "approvals": approvals }));
            (settings, None, "revised")
        }
        SettingsEdit::Rollback if newest.rev == 0 => {
            return Ok(SettingsWrite::Invalid(vec![(
                String::new(),
                "no revision to roll back yet".to_owned(),
            )]));
        }
        // The revision before an upgrade's lacks what the upgrade moved into the settings, such as the approved
        // spending limits, so going back to it would put the defaults in force.
        SettingsEdit::Rollback if newest.by == Some(upgrade()) => {
            return Ok(SettingsWrite::Invalid(vec![(
                String::new(),
                "an upgrade made the newest revision, which cannot be rolled back; change the settings instead"
                    .to_owned(),
            )]));
        }
        SettingsEdit::Rollback => {
            let settings: Value = tx
                .query_opt(PREVIOUS, &[&newest.rev])
                .await?
                .map(|row| row.get(0))
                .unwrap_or_else(|| json!({}));
            if settings.get("approvals") != newest.settings.get("approvals") {
                return Ok(SettingsWrite::Invalid(vec![(
                    "approvals".into(),
                    "the last change switched the passkey check: use PUT /settings/approvals/passkey"
                        .into(),
                )]));
            }
            if let Some(by) = by.as_object_mut() {
                by.insert("kind".to_owned(), json!("rollback"));
            }
            (settings, Some(newest.rev), "rolled_back")
        }
    };
    let faults = check(&settings);
    if !faults.is_empty() {
        return Ok(SettingsWrite::Invalid(faults));
    }
    let changes = changes(&newest.settings, &settings);
    if changes.is_empty() {
        return Ok(SettingsWrite::Written {
            revision: newest,
            changes,
            etag,
        });
    }
    let rev = newest.rev + 1;
    let switched = crate::outgoing::notifications_enabled(&newest.settings)
        != crate::outgoing::notifications_enabled(&settings);
    let row = tx
        .query_one(
            INSERT,
            &[
                &rev,
                &by,
                &newest.rev,
                &settings,
                &Json(&changes),
                &rollback_of,
            ],
        )
        .await?;
    if switched {
        let zone = crate::goals::drive::person_zone_in_tx(tx).await?;
        crate::outgoing::suppress(tx, crate::outgoing::now_utc(), &zone).await?;
    }
    tx.execute(EVENT, &[&kind, &format!("r{rev}")]).await?;
    let revision = SettingsRevision::from_row(&row);
    let etag = revision.etag_with_responsibilities(&person, picture, &areas);
    Ok(SettingsWrite::Written {
        revision,
        changes,
        etag,
    })
}

fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        patch.clone_into(target);
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(target) = target else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            target.shift_remove(key);
        } else {
            merge(target.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

fn leaves_map<'a>(items: &'a [(Vec<&'a str>, &'a Value)]) -> HashMap<&'a [&'a str], &'a Value> {
    items.iter().map(|(p, v)| (p.as_slice(), *v)).collect()
}

pub(crate) fn changes(old: &Value, new: &Value) -> Vec<Value> {
    // Leaves are matched by key slices, not dotted paths, because a key may contain a dot.
    let (before, after) = (leaves(old), leaves(new));
    let (was, is) = (leaves_map(&before), leaves_map(&after));
    before
        .iter()
        .map(|(p, _)| p.as_slice())
        .chain(
            after
                .iter()
                .map(|(p, _)| p.as_slice())
                .filter(|p| !was.contains_key(p)),
        )
        .filter_map(|p| {
            let (from, to) = (was.get(p), is.get(p));
            (from != to).then(|| json!({"path": p.join("."), "from": from, "to": to}))
        })
        .collect()
}

fn leaves(value: &Value) -> Vec<(Vec<&str>, &Value)> {
    fn walk<'a>(
        value: &'a Value,
        path: &mut Vec<&'a str>,
        out: &mut Vec<(Vec<&'a str>, &'a Value)>,
    ) {
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                for (key, value) in fields {
                    path.push(key.as_str());
                    walk(value, path, out);
                    path.pop();
                }
            }
            _ if !path.is_empty() => out.push((path.clone(), value)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut Vec::new(), &mut out);
    out
}
