//! An outside screen-summary tool as one source of the list, until LINA reads the screen itself (lina#1966, D7).
//!
//! The operator names a program that wraps the tool's own command (`serve --screen-summaries <program>`). The core runs
//! `<program> <from> <until>` with two RFC 3339 times, and the program prints one JSON object a line:
//! `{"id", "from", "until", "text"}`, with an optional `"title"`. The core only reads what it prints.
//!
//! The source starts switched off, and only the owner switches it on: a summary names no app, so app and site
//! exclusions cannot be enforced on it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use rustix::process::Pid;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use uuid::Uuid;

use super::coverage::{self, Report, Switch, rfc3339};
use super::sources::{self, Kind, NewSource, Source};
use super::writer::{self, Kept, Observation};
use super::{CaptureError, time};
use crate::process::kill_trees;
use crate::store::{Store, Transaction};

pub const INSTANCE: &str = "outside-screen-summary";
pub const DESCRIPTION: &str = "Screen summaries another tool made, read until LINA reads the screen itself. \
    Forgetting them in LINA does not delete that tool's own copy.";
/// A summary is written after the time it covers, so each pass looks back this far again.
const LOOK_BACK: TimeDelta = TimeDelta::hours(1);
/// How long the program may take.
pub const LIMIT: Duration = Duration::from_secs(30);
const MOST_OUTPUT: u64 = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Import {
    Read(Vec<Kept>),
    /// The program failed. The code is recorded in the source's coverage.
    Failed(&'static str),
    Off,
    /// LINA reads the screen itself, so the program was not run and the source is switched off.
    Cut,
}

fn registration(device: &str) -> NewSource {
    NewSource {
        instance: INSTANCE.to_owned(),
        kind: Kind::Periodic,
        observes: "screen_summary".to_owned(),
        device: device.to_owned(),
        description: DESCRIPTION.to_owned(),
        raw_retention_days: Some(30),
        never_capture: sources::default_rules(),
        stall_after_seconds: 30 * 60,
        enabled: false,
    }
}

enum Next {
    /// The source, and the time to ask from.
    Run(Uuid, DateTime<Utc>),
    Stop(Import),
}

fn report(since: DateTime<Utc>, now: DateTime<Utc>, switch: Switch) -> Report {
    Report {
        from: rfc3339(since),
        until: rfc3339(now),
        switch,
        blocked: None,
        last_read_at: None,
        oldest_pending_at: None,
        dropped: 0,
    }
}

/// One pass over `[since, now)`, where `since` is when the pass before it ended.
pub async fn import(
    store: &Store,
    program: &Path,
    limit: Duration,
    device: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Import, CaptureError> {
    let next = store
        .shared(async |tx| Ok(prepare(tx, device, since, now).await))
        .await??;
    let (source, from) = match next {
        Next::Run(source, from) => (source, from),
        Next::Stop(import) => return Ok(import),
    };
    let read = run(program, limit, from, now).await;
    store
        .shared(async |tx| Ok(keep(tx, source, read, since, now).await))
        .await?
}

/// Whether the pass up to `now` may not collect. A switch after `now` belongs to the next pass.
fn is_off(source: &Source, now: DateTime<Utc>) -> bool {
    !source.enabled || source.switched_at >= now
}

/// Records a pass that did not collect. Only the switch history knows which part of it was off.
async fn record_off(
    tx: &Transaction<'_>,
    source: &Source,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), CaptureError> {
    let given = if !source.enabled && source.switched_at <= since {
        report(since, now, Switch::Off)
    } else {
        Report {
            blocked: Some("switched_off".to_owned()),
            ..report(since, now, Switch::On)
        }
    };
    let checked = coverage::check(source, &given, now)?;
    coverage::record(tx, source, &checked).await?;
    Ok(())
}

async fn keep(
    tx: &Transaction<'_>,
    source: Uuid,
    read: Result<Vec<Observation>, &'static str>,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Import, CaptureError> {
    // The owner may have switched it while the program ran.
    let source = &sources::lock(tx, source).await?;
    if is_off(source, now) {
        record_off(tx, source, since, now).await?;
        return Ok(Import::Off);
    }
    // The time before the switch was not read, so the pass does not cover it.
    let since = since.max(source.switched_at);
    let code = match read {
        Ok(mut items) => {
            // A summary that began before the switch tells of time the source was off.
            items.retain(|item| {
                time("from", &item.observed_at).is_ok_and(|began| began >= source.switched_at)
            });
            // The next passes read a refused summary again, so it must not fail them all.
            let read = items.len();
            items.retain(|item| writer::takes(item, now));
            let pass = Report {
                last_read_at: Some(rfc3339(now)),
                dropped: (read - items.len()) as u32,
                ..report(since, now, Switch::On)
            };
            let (kept, _) = writer::periodic(tx, source, &items, &pass, now).await?;
            return Ok(Import::Read(kept));
        }
        Err(code) => code,
    };
    let failed = Report {
        blocked: Some(code.to_owned()),
        ..report(since, now, Switch::On)
    };
    writer::periodic(tx, source, &[], &failed, now).await?;
    Ok(Import::Failed(code))
}

async fn prepare(
    tx: &Transaction<'_>,
    device: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Next, CaptureError> {
    let mut own = registration(device);
    // A later release may describe the source in other words than the one that registered it.
    if let Some(kept) = sources::named(tx, INSTANCE).await? {
        own.description = kept.description;
    }
    let source = sources::register(tx, &own).await?;
    let cut = sources::own_screen_reading(tx).await?;
    if cut {
        sources::set_enabled(tx, source.id, false, now).await?;
    }
    if cut || is_off(&source, now) {
        record_off(tx, &source, since, now).await?;
        return Ok(Next::Stop(if cut { Import::Cut } else { Import::Off }));
    }
    let read = coverage::last_read(tx, &source).await?;
    let from = (read.unwrap_or(since) - LOOK_BACK).max(source.switched_at);
    Ok(Next::Run(source.id, from))
}

#[derive(Deserialize)]
struct Summary {
    id: String,
    from: String,
    until: String,
    text: String,
    title: Option<String>,
}

/// Everything the program printed, or the code of why it cannot be trusted. Half an answer is a failure.
async fn run(
    program: &Path,
    limit: Duration,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Observation>, &'static str> {
    let mut command = Command::new(program);
    command
        .args([rfc3339(from), rfc3339(until)])
        // The program is outside LINA: it gets none of the core's keys.
        .env_clear()
        .envs(
            ["HOME", "PATH"]
                .iter()
                .filter_map(|name| Some((name, std::env::var_os(name)?))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| "command_missing")?;
    let group = child
        .id()
        .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?));
    let mut stdout = child
        .stdout
        .take()
        .ok_or("command_failed")?
        .take(MOST_OUTPUT + 1);
    let mut printed = Vec::new();
    let answered = tokio::time::timeout(limit, async {
        stdout.read_to_end(&mut printed).await?;
        if printed.len() as u64 > MOST_OUTPUT {
            return Ok(None);
        }
        child.wait().await.map(Some)
    })
    .await;
    let status = match answered {
        Ok(Ok(Some(status))) => status,
        stopped => {
            if let Some(group) = group {
                let _ = tokio::task::spawn_blocking(move || kill_trees(&[group])).await;
            }
            return Err(match stopped {
                Err(_) => "command_timeout",
                Ok(Ok(_)) => "output_invalid",
                Ok(Err(_)) => "command_failed",
            });
        }
    };
    if !status.success() {
        return Err("command_failed");
    }
    parse(&printed).ok_or("output_invalid")
}

fn parse(printed: &[u8]) -> Option<Vec<Observation>> {
    std::str::from_utf8(printed)
        .ok()?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let summary: Summary = serde_json::from_str(line).ok()?;
            time("from", &summary.from).ok()?;
            time("until", &summary.until).ok()?;
            let mut fields = Map::new();
            if let Some(title) = summary.title {
                fields.insert("title".to_owned(), Value::String(title));
            }
            Some(Observation {
                native_event_id: summary.id,
                revision: None,
                text: summary.text,
                fields,
                observed_at: summary.from,
                observed_until: Some(summary.until),
            })
        })
        .collect()
}
