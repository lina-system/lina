//! The source registry: one row says what a source is, where it runs and what may be kept from it.

use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use super::coverage::{self, Interval, State};
use super::{CaptureError, invalid};
use crate::permissions::redact;
use crate::store::Transaction;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// One item handed over on purpose.
    Submission,
    /// A reader that looks again every so often.
    Periodic,
    /// A reader that hands over what it observes as it happens.
    Stream,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Submission => "submission",
            Self::Periodic => "periodic",
            Self::Stream => "stream",
        }
    }
}

/// What a client registers. The store grades the source.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSource {
    pub instance: String,
    pub kind: Kind,
    pub observes: String,
    pub device: String,
    pub description: String,
    /// `None` keeps an original until the owner deletes it.
    pub raw_retention_days: Option<i32>,
    #[serde(default = "default_rules")]
    pub never_capture: String,
    pub stall_after_seconds: i32,
    pub enabled: bool,
}

pub(super) fn default_rules() -> String {
    "default".to_owned()
}

#[derive(Clone, Debug)]
pub struct Source {
    pub id: Uuid,
    pub instance: String,
    pub kind: Kind,
    pub observes: String,
    pub device: String,
    pub description: String,
    pub grade: String,
    pub raw_retention_days: Option<i32>,
    pub never_capture: String,
    pub stall_after: TimeDelta,
    pub enabled: bool,
    /// Since when `enabled` has its value: the last switch, or the registration.
    pub switched_at: DateTime<Utc>,
}

/// A source with what its coverage and originals say about it now.
#[derive(Clone, Debug)]
pub struct Listed {
    pub source: Source,
    pub latest: Option<Interval>,
    pub last_keep_at: Option<DateTime<Utc>>,
    /// Counted originals: one for each event, without an outside summary of a screen LINA read itself.
    pub originals: i64,
}

impl Listed {
    /// `None` for a submission, which collects nothing on its own.
    pub fn state(&self, now: DateTime<Utc>) -> Option<(State, Option<String>)> {
        (self.source.kind != Kind::Submission)
            .then(|| coverage::current(&self.source, self.latest.as_ref(), now))
    }
}

const COLUMNS: &str =
    "s.source_id, s.instance, s.kind, s.observes, s.device, s.description, s.grade,
    s.raw_retention_days, s.never_capture, s.stall_after_seconds, s.enabled, s.switched_at";

fn source(row: &Row) -> Source {
    Source {
        id: row.get("source_id"),
        instance: row.get("instance"),
        kind: match row.get("kind") {
            "submission" => Kind::Submission,
            "periodic" => Kind::Periodic,
            _ => Kind::Stream,
        },
        observes: row.get("observes"),
        device: row.get("device"),
        description: row.get("description"),
        grade: row.get("grade"),
        raw_retention_days: row.get("raw_retention_days"),
        never_capture: row.get("never_capture"),
        stall_after: TimeDelta::seconds(row.get::<_, i32>("stall_after_seconds").into()),
        enabled: row.get("enabled"),
        switched_at: row.get::<_, SystemTime>("switched_at").into(),
    }
}

fn check(new: &NewSource) -> Result<(), CaptureError> {
    static INSTANCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[a-z0-9][a-z0-9._-]{0,63}$").unwrap());
    static OBSERVES: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z][a-z_]{0,39}$").unwrap());
    static RULES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[a-z][a-z0-9_-]{0,63}$").unwrap());
    for (name, value, pattern) in [
        ("instance", &new.instance, &INSTANCE),
        ("observes", &new.observes, &OBSERVES),
        ("never_capture", &new.never_capture, &RULES),
    ] {
        if !pattern.is_match(value) {
            return Err(invalid(format!("{name} must match {}", pattern.as_str())));
        }
    }
    if new.device.trim().is_empty() || new.description.trim().is_empty() {
        return Err(invalid("device and description must not be blank"));
    }
    if new.raw_retention_days.is_some_and(|days| days < 1) || new.stall_after_seconds < 1 {
        return Err(invalid(
            "raw_retention_days and stall_after_seconds must be at least 1",
        ));
    }
    Ok(())
}

/// Adds a source. Registering the same source again returns the row there is, whatever its switch says now.
pub async fn register(tx: &Transaction<'_>, new: &NewSource) -> Result<Source, CaptureError> {
    check(new)?;
    let (device, description) = (
        redact::captured(&new.device),
        redact::captured(&new.description),
    );
    tx.execute(
        "INSERT INTO capture.sources (instance, kind, observes, device, description, raw_retention_days, never_capture,
             stall_after_seconds, enabled)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (holder, instance) DO NOTHING",
        &[
            &new.instance,
            &new.kind.as_str(),
            &new.observes,
            &device,
            &description,
            &new.raw_retention_days,
            &new.never_capture,
            &new.stall_after_seconds,
            &new.enabled,
        ],
    )
    .await?;
    let kept = named(tx, &new.instance)
        .await?
        .ok_or(CaptureError::Missing)?;
    let same = kept.kind == new.kind
        && kept.observes == new.observes
        && kept.device == device
        && kept.description == description
        && kept.raw_retention_days == new.raw_retention_days
        && kept.never_capture == new.never_capture
        && kept.stall_after == TimeDelta::seconds(new.stall_after_seconds.into());
    if !same {
        return Err(CaptureError::Taken(new.instance.clone()));
    }
    Ok(kept)
}

pub(super) async fn named(
    tx: &Transaction<'_>,
    instance: &str,
) -> Result<Option<Source>, CaptureError> {
    let sql = format!(
        "SELECT {COLUMNS} FROM capture.sources AS s
         WHERE s.instance = $1 AND s.holder = public.lina_current_person()"
    );
    let row = tx.query_opt(&sql, &[&instance]).await?;
    Ok(row.as_ref().map(source))
}

pub async fn get(tx: &Transaction<'_>, id: Uuid) -> Result<Source, CaptureError> {
    let sql = format!("SELECT {COLUMNS} FROM capture.sources AS s WHERE s.source_id = $1");
    let row = tx.query_opt(&sql, &[&id]).await?;
    row.as_ref().map(source).ok_or(CaptureError::Missing)
}

/// The source as it is now, with its switch held still until the transaction ends.
pub(super) async fn lock(tx: &Transaction<'_>, id: Uuid) -> Result<Source, CaptureError> {
    let sql =
        format!("SELECT {COLUMNS} FROM capture.sources AS s WHERE s.source_id = $1 FOR UPDATE");
    let row = tx.query_opt(&sql, &[&id]).await?;
    row.as_ref().map(source).ok_or(CaptureError::Missing)
}

pub async fn set_enabled(
    tx: &Transaction<'_>,
    id: Uuid,
    enabled: bool,
    now: DateTime<Utc>,
) -> Result<Source, CaptureError> {
    let sql = format!(
        "UPDATE capture.sources AS s SET enabled = $2,
             switched_at = CASE WHEN s.enabled <> $2 THEN $3 ELSE s.switched_at END
         WHERE s.source_id = $1 RETURNING {COLUMNS}"
    );
    let row = tx
        .query_opt(&sql, &[&id, &enabled, &SystemTime::from(now)])
        .await?;
    row.as_ref().map(source).ok_or(CaptureError::Missing)
}

pub async fn list(tx: &Transaction<'_>) -> Result<Vec<Listed>, CaptureError> {
    let sql = format!(
        "SELECT {COLUMNS}, c.from_at, c.until_at, c.blocked, c.last_read_at, c.last_keep_at, c.oldest_pending_at,
             CASE WHEN EXISTS (SELECT 1 FROM capture.off_times AS w WHERE w.source_id = s.source_id
                 AND w.from_at < c.until_at AND w.until_at >= c.until_at) THEN 'off' ELSE c.switch END AS switch,
             c.dropped + c.refused AS dropped, o.kept_at, o.originals
         FROM capture.sources AS s
         LEFT JOIN LATERAL (SELECT * FROM capture.coverage AS c WHERE c.source_id = s.source_id
             ORDER BY c.until_at DESC, c.coverage_id DESC LIMIT 1) AS c ON true
         CROSS JOIN LATERAL (SELECT max(o.received_at) AS kept_at, count(*) AS originals
             FROM capture.counted_originals AS o WHERE o.source_id = s.source_id) AS o
         ORDER BY s.instance"
    );
    let rows = tx.query(&sql, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let latest = row
                .get::<_, Option<SystemTime>>("from_at")
                .map(|_| Interval::from_row(row));
            let kept = row
                .get::<_, Option<SystemTime>>("kept_at")
                .map(DateTime::<Utc>::from);
            Listed {
                source: source(row),
                last_keep_at: kept.max(latest.as_ref().and_then(|c| c.last_keep_at)),
                latest,
                originals: row.get("originals"),
            }
        })
        .collect())
}

/// Whether LINA reads the holder's screen itself, which ends the outside summaries.
pub async fn own_screen_reading(tx: &Transaction<'_>) -> Result<bool, CaptureError> {
    let sql = "SELECT EXISTS (SELECT 1 FROM capture.sources
        WHERE observes = 'screen' AND first_read_at IS NOT NULL)";
    Ok(tx.query_one(sql, &[]).await?.get(0))
}
