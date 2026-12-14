//! How a conversation request's prompt-cache evidence is kept in `public.model_calls.cache_evidence`, and how a local
//! day's requests are read back for [`super::ledger`].

use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Event, EventKind, Ledger, Report, day_bounds, ledger, local_day};
use crate::store::{StoreError, Transaction};
use crate::wire::frame::CacheReport;

/// Every request of each main-stream turn with a request in `[$1, $2)`, whenever it was sent, so a turn across midnight
/// keeps all its rewrites and its first one; and the last earlier request of each of those streams, which the first of
/// them is assessed against. A failed request carries no usage and stays out of a stream.
const DAY: &str = "WITH touched AS (
        SELECT DISTINCT agent_id, conversation_id, purpose, turn_id FROM public.model_calls
        WHERE conversation_id IS NOT NULL AND purpose IN ('turn', 'goal_turn')
            AND started_at >= $1 AND started_at < $2
    ), turns AS (
        SELECT c.* FROM public.model_calls AS c
            JOIN touched USING (agent_id, conversation_id, purpose, turn_id)
    ), first AS (
        SELECT agent_id, conversation_id, purpose, min(started_at) AS at FROM turns
        GROUP BY agent_id, conversation_id, purpose
    ), before AS (
        SELECT DISTINCT ON (c.agent_id, c.conversation_id, c.purpose) c.*
        FROM public.model_calls AS c JOIN first USING (agent_id, conversation_id, purpose)
        WHERE c.started_at < first.at AND NOT c.failed
        ORDER BY c.agent_id, c.conversation_id, c.purpose, c.started_at DESC, c.call_id DESC
    )
    SELECT call_id, agent_id, conversation_id, purpose, turn_id,
        (extract(epoch FROM started_at) * 1000)::bigint, failed, model, usage, cache_evidence
    FROM (SELECT * FROM turns UNION ALL SELECT * FROM before) AS calls
    ORDER BY started_at, call_id";

/// This process of the core: every request it records names it, so a request after a restart names another.
static INSTANCE: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn stamp_millis(at: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(at).map(stamp)
}

fn millis(value: &Value) -> Option<i64> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|at| at.timestamp_millis())
}

/// A core event of a conversation stream, kept on the next request of that stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The core placed a summary in the conversation's prefix, or the engine compacted the session.
    CompactionCommitted,
}

/// The `cache_evidence` of one conversation request: what the gateway reported, this process, and the core events
/// seen since the stream's previous request.
pub fn evidence(report: Option<&CacheReport>, seen: &[(Seen, SystemTime)]) -> Value {
    let mut object = Map::new();
    if let Some(r) = report {
        if let Some(provider) = &r.provider {
            object.insert("provider".into(), json!(provider));
        }
        for (key, count) in [
            ("eligible_prefix_tokens", r.eligible_prefix_tokens),
            ("new_suffix_write_tokens", r.new_suffix_write_tokens),
            ("write_micro_usd_per_mtok", r.write_micro_usd_per_mtok),
        ] {
            if let Some(count) = count {
                object.insert(key.into(), json!(count));
            }
        }
        if let Some(at) = r
            .expires_at
            .and_then(|ms| i64::try_from(ms).ok())
            .and_then(stamp_millis)
        {
            object.insert("expires_at".into(), json!(at));
        }
    }
    object.insert("instance".into(), json!(*INSTANCE));
    if !seen.is_empty() {
        let events: Vec<Value> = seen
            .iter()
            .map(|(kind, at)| {
                let kind = match kind {
                    Seen::CompactionCommitted => "compaction_committed",
                };
                json!({"kind": kind, "at": stamp((*at).into())})
            })
            .collect();
        object.insert("events".into(), Value::Array(events));
    }
    Value::Object(object)
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64()
}

fn event(agent: &str, conversation: &str, row: &Value) -> Option<Event> {
    let kind = match row["kind"].as_str()? {
        "compaction_committed" => EventKind::CompactionCommitted,
        "memory_reinserted" => EventKind::MemoryReinserted {
            prefix: row["location"] == "prefix",
        },
        "frozen_plugin_section_restore_failed" => EventKind::FrozenPluginSectionRestoreFailed,
        _ => EventKind::Unrelated,
    };
    Some(Event {
        agent: agent.to_owned(),
        conversation: conversation.to_owned(),
        at: millis(&row["at"])?,
        kind,
    })
}

/// The breaks among the requests this transaction can see (one agent's, in its scope) of the turns with a request on
/// `day` in `zone`. A break belongs to the day of its first rewrite, so the ledger also holds the breaks of turns that
/// began breaking the day before: they are not that day's, but their rewrites after midnight count in its cost. The
/// undecided requests are only `day`'s.
pub async fn day_of(tx: &Transaction<'_>, zone: Tz, day: NaiveDate) -> Result<Ledger, StoreError> {
    let (start, end) = day_bounds(zone, day);
    let at = |ms: i64| {
        SystemTime::from(DateTime::<Utc>::from_timestamp_millis(ms).expect("a day is in range"))
    };
    let rows = tx.query(DAY, &[&at(start), &at(end)]).await?;
    let (mut calls, mut events) = (Vec::with_capacity(rows.len()), Vec::new());
    for row in &rows {
        let agent: String = row.get::<_, Option<String>>(1).unwrap_or_default();
        let conversation = row.get::<_, Uuid>(2).to_string();
        let usage: Value = row.get::<_, Option<Value>>(8).unwrap_or(Value::Null);
        let kept: Value = row.get::<_, Option<Value>>(9).unwrap_or(Value::Null);
        let details = &usage["prompt_tokens_details"];
        events.extend(
            kept["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| event(&agent, &conversation, e)),
        );
        calls.push(Call {
            id: row.get::<_, i64>(0).to_string(),
            purpose: row.get(3),
            turn: row
                .get::<_, Option<Uuid>>(4)
                .map(|t| t.to_string())
                .unwrap_or_default(),
            started_at: row.get(5),
            failed: row.get(6),
            model: row.get(7),
            cache_read: count(&details["cached_tokens"]),
            cache_write: count(&details["cache_write_tokens"]),
            report: Report {
                provider: kept["provider"].as_str().map(str::to_owned),
                eligible_prefix: count(&kept["eligible_prefix_tokens"]),
                new_suffix_write: count(&kept["new_suffix_write_tokens"]),
                write_micro_usd_per_mtok: count(&kept["write_micro_usd_per_mtok"]),
                expires_at: millis(&kept["expires_at"]),
            },
            instance: kept["instance"].as_str().map(str::to_owned),
            agent,
            conversation,
        });
    }
    let before = day.pred_opt().expect("a day before exists");
    let mut found = ledger(&calls, &events, zone, &[before, day]);
    found.insufficient.retain(|id| {
        calls
            .iter()
            .any(|c| &c.id == id && local_day(zone, c.started_at) == day)
    });
    Ok(found)
}
