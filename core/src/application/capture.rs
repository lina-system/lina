//! The list of everything LINA takes in: capture's own sources beside the messenger readers and conversations, whose
//! owners project their state here. `capture` cannot reach those two, so it holds no authority over them.

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::capture::CaptureError;
use crate::capture::coverage::{State, rfc3339};
use crate::capture::sources::{self, Kind, Listed, Source};
use crate::memory::keep::passes::{self, Reader};
use crate::memory::readers::PASS_INTERVAL;
use crate::store::Store;
use crate::talk::queries;

pub async fn registry(
    store: &Store,
    owner: &Client,
    now: DateTime<Utc>,
) -> Result<Vec<Value>, CaptureError> {
    let own = store
        .shared(async |tx| Ok(sources::list(tx).await))
        .await??;
    let mut entries: Vec<Value> = own.iter().map(|listed| captured(listed, now)).collect();
    entries.extend(
        passes::readers(owner)
            .await?
            .iter()
            .map(|r| messenger(r, now)),
    );
    entries.push(conversation(queries::last_owner_message_at(owner).await?));
    Ok(entries)
}

/// A source as its registration describes it.
pub fn described(source: &Source) -> Value {
    json!({
        "owner": "capture",
        "id": source.id,
        "instance": source.instance,
        "kind": source.kind,
        "observes": source.observes,
        "device": source.device,
        "description": source.description,
        "grade": source.grade,
        "raw_retention_days": source.raw_retention_days,
        "never_capture": source.never_capture,
        "stall_after_seconds": source.stall_after.num_seconds(),
        "enabled": source.enabled,
    })
}

fn captured(listed: &Listed, now: DateTime<Utc>) -> Value {
    let (state, reason) = listed.state(now).unzip();
    let latest = listed.latest.as_ref();
    let pending = latest.and_then(|c| c.oldest_pending_at);
    let mut entry = described(&listed.source);
    entry["state"] = json!(state);
    entry["reason"] = json!(reason.flatten());
    entry["last_read_at"] = json!(latest.and_then(|c| c.last_read_at).map(rfc3339));
    entry["last_keep_at"] = json!(listed.last_keep_at.map(rfc3339));
    entry["pending_seconds"] = json!(pending.map(|at| (now - at).num_seconds()));
    entry["dropped"] = json!(latest.map(|c| c.dropped));
    entry["originals"] = json!(listed.originals);
    entry
}

fn messenger(reader: &Reader, now: DateTime<Utc>) -> Value {
    let quiet = TimeDelta::from_std(PASS_INTERVAL * 3).expect("three pass intervals fit");
    let (state, reason) = if reader.enabled == Some(false) {
        (State::Off, None)
    } else if reader.held || reader.failed_at > reader.good_at {
        (State::Blocked, reader.failed_code.as_deref())
    } else if reader.good_at.is_none_or(|at| now - at > quiet) {
        (State::NotRecorded, None)
    } else {
        (State::Covered, None)
    };
    json!({
        "owner": "channels",
        "instance": reader.channel,
        "kind": Kind::Periodic,
        "observes": "messages",
        "device": reader.node,
        "grade": "external",
        "enabled": reader.enabled,
        "state": state,
        "reason": reason,
        "last_read_at": reader.good_at.map(rfc3339),
    })
}

fn conversation(last_message_at: Option<DateTime<Utc>>) -> Value {
    json!({
        "owner": "talk",
        "instance": "conversations",
        "kind": Kind::Submission,
        "observes": "messages",
        "grade": "owner",
        "last_keep_at": last_message_at.map(rfc3339),
    })
}
