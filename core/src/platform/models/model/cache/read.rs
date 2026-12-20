//! How a conversation request's prompt-cache evidence is kept in `public.model_calls.cache_evidence`, and how a local
//! day's requests are read back for [`super::ledger`].

use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{Call, Event, EventKind, Ledger, Report, day_bounds, ledger};
use crate::goals::drive::person_zone;
use crate::store::{Store, StoreError, Transaction};
use crate::talk;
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

/// The person's zone, whose days the breaks are told in: UTC when they set none or one that is not a zone.
pub async fn zone(store: &Store) -> Result<Tz, StoreError> {
    Ok(person_zone(store).await?.parse().unwrap_or(Tz::UTC))
}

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

/// The `cache_evidence` of one conversation request: what the gateway reported, and this process.
pub fn evidence(report: Option<&CacheReport>) -> Value {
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
/// began breaking on an earlier day: they are not that day's, but their rewrites on it count in its cost.
pub async fn day_of(
    tx: &Transaction<'_>,
    zone: Tz,
    day_start_hour: u8,
    day: NaiveDate,
) -> Result<Ledger, StoreError> {
    let (start, end) = day_bounds(zone, day_start_hour, day);
    let at = |ms: i64| {
        SystemTime::from(DateTime::<Utc>::from_timestamp_millis(ms).expect("a day is in range"))
    };
    let rows = tx.query(DAY, &[&at(start), &at(end)]).await?;
    let (mut calls, mut events, mut conversations) =
        (Vec::with_capacity(rows.len()), Vec::new(), Vec::new());
    for row in &rows {
        let agent: String = row.get::<_, Option<String>>(1).unwrap_or_default();
        let id: Uuid = row.get(2);
        conversations.push(id);
        let conversation = id.to_string();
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
    // A compaction is kept on its conversation, not on a request, so a turn that failed after it or a restart loses
    // none: only the placements after the first request read and up to the last count.
    if let (Some(first), Some(last)) = (calls.first(), calls.last()) {
        conversations.sort_unstable();
        conversations.dedup();
        let placed = talk::compacted(
            tx,
            &conversations,
            at(first.started_at),
            at(last.started_at),
        )
        .await?;
        events.extend(placed.into_iter().map(|(agent, conversation, at)| Event {
            agent,
            conversation: conversation.to_string(),
            at,
            kind: EventKind::CompactionCommitted,
        }));
    }
    Ok(ledger(&calls, &events, zone, day_start_hour, &[day]))
}
