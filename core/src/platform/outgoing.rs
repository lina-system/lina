//! Single outgoing notification record (`public.outgoing`), pacing, required purposes, and
//! do-not-disturb policy (lina#177).

pub mod classify;
pub mod dispatch;
pub mod dnd;
pub mod pacing;

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

pub use classify::{ClassifyInput, can_upgrade, classify, counts_for_badge, interruption_level};
pub use dispatch::{
    DISPATCH_TICK, DigestEntry, DispatchBatch, Released, dispatch_due, drop_due_for_reenable,
    notifications_enabled, released_since,
};
pub use dnd::{DndState, DndStatus, DndWriteResult, dnd_allows, read_dnd, write_dnd};
pub use pacing::{DEFAULT_MAX_DELAY_SECS, DeliverAfterInput, compute_deliver_after};

/// Unique identifier for a row in `public.outgoing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutgoingId(pub Uuid);

/// What produced the outgoing record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Approval,
    HandOver,
    GoalEnd,
    Monitor,
    FollowUp,
    Report,
    Notice,
    ReachOut,
    Risk,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Approval => "approval",
            Self::HandOver => "hand_over",
            Self::GoalEnd => "goal_end",
            Self::Monitor => "monitor",
            Self::FollowUp => "follow_up",
            Self::Report => "report",
            Self::Notice => "notice",
            Self::ReachOut => "reach_out",
            Self::Risk => "risk",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "question" => Some(Self::Question),
            "approval" => Some(Self::Approval),
            "hand_over" => Some(Self::HandOver),
            "goal_end" => Some(Self::GoalEnd),
            "monitor" => Some(Self::Monitor),
            "follow_up" => Some(Self::FollowUp),
            "report" => Some(Self::Report),
            "notice" => Some(Self::Notice),
            "reach_out" => Some(Self::ReachOut),
            "risk" => Some(Self::Risk),
            _ => None,
        }
    }
}

/// Required purpose of every outgoing notification (Added 2026-12-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Acknowledgement,
    Answer,
    Result,
    Attention,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acknowledgement => "acknowledgement",
            Self::Answer => "answer",
            Self::Result => "result",
            Self::Attention => "attention",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "acknowledgement" => Some(Self::Acknowledgement),
            "answer" => Some(Self::Answer),
            "result" => Some(Self::Result),
            "attention" => Some(Self::Attention),
            _ => None,
        }
    }
}

/// Pacing class of an outgoing record. Strictly upgrade-only: `listed` < `later` < `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Listed,
    Later,
    Now,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Later => "later",
            Self::Now => "now",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "listed" => Some(Self::Listed),
            "later" => Some(Self::Later),
            "now" => Some(Self::Now),
            _ => None,
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::Listed => 0,
            Self::Later => 1,
            Self::Now => 2,
        }
    }
}

/// Delivery lifecycle state of a `public.outgoing` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Sent,
    Held,
    Dropped,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Held => "held",
            Self::Dropped => "dropped",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "sent" => Some(Self::Sent),
            "held" => Some(Self::Held),
            "dropped" => Some(Self::Dropped),
            _ => None,
        }
    }
}

/// Platform interruption level mapped from `(Kind, Class)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InterruptionLevel {
    TimeSensitive,
    Active,
    Passive,
    None,
}

impl InterruptionLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TimeSensitive => "time-sensitive",
            Self::Active => "active",
            Self::Passive => "passive",
            Self::None => "none",
        }
    }
}

/// Required structured payload for `Purpose::Attention` outgoing records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attention {
    pub question: String,
    pub options: Vec<String>,
    pub recommended: String,
}

impl Attention {
    pub fn validate(&self) -> Result<(), OutgoingError> {
        if self.question.trim().is_empty() {
            return Err(OutgoingError::InvalidAttention(
                "attention requires a non-empty question".to_owned(),
            ));
        }
        let non_empty_options: Vec<&str> = self
            .options
            .iter()
            .map(|o| o.trim())
            .filter(|o| !o.is_empty())
            .collect();
        if non_empty_options.is_empty() {
            return Err(OutgoingError::InvalidAttention(
                "attention requires at least one option".to_owned(),
            ));
        }
        if self.recommended.trim().is_empty() {
            return Err(OutgoingError::InvalidAttention(
                "attention requires a recommended option".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Typed validation and persistence errors for `public.outgoing`.
#[derive(Debug, thiserror::Error)]
pub enum OutgoingError {
    #[error("purpose is required and must be one of acknowledgement, answer, result, attention")]
    MissingPurpose,
    #[error("invalid attention payload: {0}")]
    InvalidAttention(String),
    #[error("result outgoing record requires a done goal with recorded checks")]
    GoalNotDoneAndVerified,
    #[error("a request may emit at most one acknowledgement")]
    DuplicateAcknowledgement,
    #[error("while a run is active, only result or attention outgoing records are allowed")]
    MidRunBlocked,
    #[error("risk outgoing records may only be written by core self-check paths")]
    RiskCoreOnly,
    #[error("an agent reaches out only while World is on")]
    WorldOff,
    #[error("outgoing class cannot be downgraded from {from:?} to {to:?}")]
    ClassDowngradeNotAllowed { from: Class, to: Class },
    #[error("invalid dnd settings: {0}")]
    InvalidDnd(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

impl From<tokio_postgres::Error> for OutgoingError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

/// Current UTC timestamp built from `std::time::SystemTime` (works without chrono's `clock` feature).
pub fn now_utc() -> DateTime<Utc> {
    DateTime::<Utc>::from(SystemTime::now())
}

/// Input for recording a non-risk outgoing row inside a caller's transaction.
#[derive(Clone, Debug)]
pub struct NewOutgoing<'a> {
    pub agent: &'a str,
    pub kind: Kind,
    pub purpose: Option<Purpose>,
    pub item_kind: Option<&'a str>,
    pub item_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub attention: Option<Attention>,
    pub due_at: Option<DateTime<Utc>>,
    pub deliver_after: Option<DateTime<Utc>>,
    pub once_key: Option<&'a str>,
    pub blocking: bool,
    pub irreversible_loss_on_wait: bool,
    pub monitor_exceeded: bool,
    pub failed_or_stopped_run: bool,
}

/// Input for core-only `risk` records (unresponsive node/service, account fault, backup/storage failure).
#[derive(Clone, Debug)]
pub struct NewRisk<'a> {
    pub agent: &'a str,
    pub purpose: Purpose,
    pub item_kind: Option<&'a str>,
    pub item_id: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub attention: Option<Attention>,
    pub once_key: Option<&'a str>,
}

/// Input for synchronizing an unresolved `public.outgoing` snapshot when its source item changes.
#[derive(Clone, Debug)]
pub struct OutgoingSync<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub purpose: Purpose,
    pub attention: Option<Attention>,
    pub due_at: Option<DateTime<Utc>>,
    pub requeue: bool,
    pub promote_blocking: bool,
}

/// Full row from `public.outgoing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingRow {
    pub id: OutgoingId,
    pub agent: String,
    pub kind: Kind,
    pub purpose: Purpose,
    pub item_kind: Option<String>,
    pub item_id: Option<String>,
    pub class: Class,
    pub state: State,
    pub title: String,
    pub body: String,
    pub attention: Option<Attention>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at_rfc3339: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliver_after_rfc3339: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_at_rfc3339: Option<String>,
    pub once_key: Option<String>,
    pub delivery_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_tag: Option<String>,
    #[serde(skip)]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub deliver_after: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub sent_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub created_at: DateTime<Utc>,
    #[serde(skip)]
    pub updated_at: DateTime<Utc>,
}

const INSERT: &str = "INSERT INTO public.outgoing (
        id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, once_key, created_at, updated_at
    ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8, $9, $10, $11, $12, $13, $14, $14)
    ON CONFLICT (once_key) WHERE once_key IS NOT NULL DO NOTHING
    RETURNING id";

const HAS_ACKNOWLEDGEMENT: &str = "SELECT EXISTS (
        SELECT 1 FROM public.outgoing
        WHERE item_kind IS NOT DISTINCT FROM $1
          AND item_id = $2
          AND purpose = 'acknowledgement'
    )";

const PROMOTE_DUE_TODAY: &str = "UPDATE public.outgoing
    SET class = 'now',
        state = CASE WHEN state = 'sent' THEN 'pending' ELSE state END,
        updated_at = $1
    WHERE resolved_at IS NULL
      AND (
          state IN ('pending', 'held')
          OR (state = 'sent' AND delivery_kind IN ('later_digest', 'dnd_summary'))
      )
      AND class = 'later'
      AND kind IN ('question', 'approval', 'hand_over')
      AND due_at IS NOT NULL
      AND due_at < $2::timestamptz
    RETURNING id";

const SYNC_FOR_ITEM: &str = "UPDATE public.outgoing
    SET title = $3,
        body = $4,
        purpose = $5,
        attention = $6,
        due_at = $7,
        class = CASE
            WHEN kind IN ('question', 'approval', 'hand_over')
                 AND (class = 'later' OR ($11 AND class = 'listed'))
                 AND $7::timestamptz IS NOT NULL
                 AND $7::timestamptz < $9::timestamptz
            THEN 'now'
            WHEN kind IN ('question', 'approval', 'hand_over')
                 AND $11
                 AND class = 'listed'
            THEN 'later'
            ELSE class
        END,
        state = CASE
            WHEN $10 THEN 'pending'
            WHEN state = 'sent'
                 AND delivery_kind IN ('later_digest', 'dnd_summary')
                 AND class = 'later'
                 AND kind IN ('question', 'approval', 'hand_over')
                 AND $7::timestamptz IS NOT NULL
                 AND $7::timestamptz < $9::timestamptz
            THEN 'pending'
            ELSE state
        END,
        resolved_at = CASE WHEN $10 THEN NULL ELSE resolved_at END,
        delivery_kind = CASE WHEN $10 THEN 'single' ELSE delivery_kind END,
        delivery_tag = CASE WHEN $10 THEN NULL ELSE delivery_tag END,
        updated_at = $8
    WHERE item_kind = $1
      AND item_id = $2
      AND (
          (resolved_at IS NULL AND state IN ('pending', 'held', 'sent'))
          OR ($10 AND state IN ('dropped', 'sent'))
      )";

const SELECT_CLASS: &str = "SELECT class FROM public.outgoing WHERE id = $1";
const UPDATE_CLASS: &str =
    "UPDATE public.outgoing SET class = $2, updated_at = now() WHERE id = $1";

const DROP_FOR_ITEM: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        resolved_at = coalesce(resolved_at, now()),
        updated_at = now()
    WHERE item_kind = $1 AND item_id = $2
      AND (state IN ('pending', 'held') OR (state = 'sent' AND resolved_at IS NULL))";

const DROP_BY_ONCE_KEY: &str = "UPDATE public.outgoing
    SET state = 'dropped',
        resolved_at = now(),
        updated_at = now()
    WHERE once_key = $1 AND state IN ('pending', 'held')";

const DROP_FOR_AGENT_TALK: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        resolved_at = coalesce(resolved_at, now()),
        updated_at = now()
    WHERE agent = $1
      AND (item_kind = 'conversation' OR kind = 'reach_out')
      AND (state IN ('pending', 'held') OR (state = 'sent' AND resolved_at IS NULL))";

const MARK_APPROVAL: &str = "UPDATE public.outgoing
    SET kind = 'approval', updated_at = now()
    WHERE item_kind = 'todo' AND item_id = $1 AND state IN ('pending', 'held')";

const OPEN_NOW_BADGE: &str = "SELECT count(*)::bigint
    FROM public.outgoing
    WHERE class = 'now'
      AND kind <> 'reach_out'
      AND state IN ('pending', 'sent', 'held')
      AND resolved_at IS NULL";

/// Records a non-risk outgoing notification inside the caller's transaction.
///
/// Enforces all four purpose invariants, mid-run blocking, single-acknowledgement cap,
/// core-only `risk` guard, single classification table, and `once_key` deduplication. A `reach_out`
/// is refused while the owner's World switch is off (`0380_world_switch.sql` drops those still open).
pub async fn record(
    tx: &Transaction<'_>,
    new: NewOutgoing<'_>,
    now: DateTime<Utc>,
    zone: &str,
) -> Result<Option<OutgoingId>, OutgoingError> {
    if new.kind == Kind::Risk {
        return Err(OutgoingError::RiskCoreOnly);
    }
    if new.kind == Kind::ReachOut && crate::world::friendships::active_since(tx).await?.is_none() {
        return Err(OutgoingError::WorldOff);
    }
    let purpose = new.purpose.ok_or(OutgoingError::MissingPurpose)?;
    validate_purpose_rules(
        tx,
        purpose,
        new.item_kind,
        new.item_id,
        new.attention.as_ref(),
    )
    .await?;

    let tz = dispatch::parse_zone(zone);
    let day_start_hour = crate::settings::day_start_hour(tx).await?;
    let class = classify(&ClassifyInput {
        kind: new.kind,
        blocking: new.blocking,
        due_at: new.due_at,
        irreversible_loss_on_wait: new.irreversible_loss_on_wait,
        monitor_exceeded: new.monitor_exceeded,
        failed_or_stopped_run: new.failed_or_stopped_run,
        now,
        zone: tz,
        day_start_hour,
    });

    insert_row(
        tx,
        new.agent,
        new.kind,
        purpose,
        new.item_kind,
        new.item_id,
        class,
        new.title,
        new.body,
        new.attention.as_ref(),
        new.due_at,
        new.deliver_after,
        new.once_key,
        now,
    )
    .await
}

/// Core-only entry point for writing `risk` rows (unresponsive node/service, account fault,
/// backup/storage failure). Always classifies as `now`.
pub async fn record_risk(
    tx: &Transaction<'_>,
    risk: NewRisk<'_>,
    now: DateTime<Utc>,
) -> Result<Option<OutgoingId>, OutgoingError> {
    if risk.purpose == Purpose::Attention {
        let attention = risk.attention.as_ref().ok_or_else(|| {
            OutgoingError::InvalidAttention(
                "attention purpose requires attention payload".to_owned(),
            )
        })?;
        attention.validate()?;
    }
    insert_row(
        tx,
        risk.agent,
        Kind::Risk,
        risk.purpose,
        risk.item_kind,
        risk.item_id,
        Class::Now,
        risk.title,
        risk.body,
        risk.attention.as_ref(),
        None,
        None,
        risk.once_key,
        now,
    )
    .await
}

/// Validates purpose invariants against the database inside the same transaction.
async fn validate_purpose_rules(
    tx: &Transaction<'_>,
    purpose: Purpose,
    item_kind: Option<&str>,
    item_id: Option<&str>,
    attention: Option<&Attention>,
) -> Result<(), OutgoingError> {
    if purpose == Purpose::Attention {
        let att = attention.ok_or_else(|| {
            OutgoingError::InvalidAttention(
                "purpose 'attention' requires question, options, and recommended".to_owned(),
            )
        })?;
        att.validate()?;
    }

    if purpose == Purpose::Result {
        if item_kind == Some("goal") {
            let Some(id_str) = item_id else {
                return Err(OutgoingError::GoalNotDoneAndVerified);
            };
            let Ok(goal_uuid) = Uuid::parse_str(id_str) else {
                return Err(OutgoingError::GoalNotDoneAndVerified);
            };
            let ok = crate::goals::goal_done_and_verified(tx, goal_uuid).await?;
            if !ok {
                return Err(OutgoingError::GoalNotDoneAndVerified);
            }
        } else {
            return Err(OutgoingError::GoalNotDoneAndVerified);
        }
    }

    if purpose == Purpose::Acknowledgement
        && let Some(id_str) = item_id
    {
        let already: bool = tx
            .query_one(HAS_ACKNOWLEDGEMENT, &[&item_kind, &id_str])
            .await?
            .get(0);
        if already {
            return Err(OutgoingError::DuplicateAcknowledgement);
        }
    }

    // While a run is actively executing for this item/goal, only `result` or `attention` is allowed.
    if !matches!(purpose, Purpose::Result | Purpose::Attention)
        && let Some(id_str) = item_id
        && let Ok(uuid) = Uuid::parse_str(id_str)
    {
        let running = crate::goals::item_has_active_run(tx, uuid).await?;
        if running {
            return Err(OutgoingError::MidRunBlocked);
        }
    }

    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "maps the columns of an outgoing row directly onto the single INSERT statement"
)]
async fn insert_row(
    tx: &Transaction<'_>,
    agent: &str,
    kind: Kind,
    purpose: Purpose,
    item_kind: Option<&str>,
    item_id: Option<&str>,
    class: Class,
    title: &str,
    body: &str,
    attention: Option<&Attention>,
    due_at: Option<DateTime<Utc>>,
    deliver_after: Option<DateTime<Utc>>,
    once_key: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<OutgoingId>, OutgoingError> {
    let id = Uuid::new_v4();
    let attention_json: Option<Json<Value>> = attention.map(|a| {
        Json(json!({
            "question": a.question,
            "options": a.options,
            "recommended": a.recommended,
        }))
    });
    let due_sys = due_at.map(SystemTime::from);
    let deliver_sys = deliver_after.map(SystemTime::from);
    let now_sys = SystemTime::from(now);

    let inserted = tx
        .query_opt(
            INSERT,
            &[
                &id,
                &agent,
                &kind.as_str(),
                &purpose.as_str(),
                &item_kind,
                &item_id,
                &class.as_str(),
                &title,
                &body,
                &attention_json,
                &due_sys,
                &deliver_sys,
                &once_key,
                &now_sys,
            ],
        )
        .await?;

    let Some(row) = inserted else {
        return Ok(None);
    };
    Ok(Some(OutgoingId(row.get(0))))
}

/// Promotes `later` blocking `question`/`approval`/`hand_over` rows whose `due_at` is today or
/// earlier in `zone` to `now`. Unresolved rows previously sent in a `later_digest` or
/// `dnd_summary` re-enter `pending` for a single urgent delivery. Strictly upgrade-only.
pub async fn promote_due_today(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<OutgoingId>, StoreError> {
    let now_sys = SystemTime::from(now);
    let tz = dispatch::parse_zone(zone);
    let day_start_hour = crate::settings::day_start_hour(tx).await?;
    let day_end = crate::day::to_sys(
        crate::day::day_bounds(
            crate::day::person_day(now, tz, day_start_hour),
            tz,
            day_start_hour,
        )
        .1,
    );
    Ok(tx
        .query(PROMOTE_DUE_TODAY, &[&now_sys, &day_end])
        .await?
        .iter()
        .map(|row| OutgoingId(row.get(0)))
        .collect())
}

/// Synchronizes unresolved `public.outgoing` rows for `(item_kind, item_id)` with revised
/// snapshot fields inside the caller's transaction.
pub async fn sync_for_item(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_id: &str,
    sync: OutgoingSync<'_>,
    now: DateTime<Utc>,
    zone: &str,
) -> Result<u64, OutgoingError> {
    if sync.purpose == Purpose::Attention {
        let attention = sync.attention.as_ref().ok_or_else(|| {
            OutgoingError::InvalidAttention(
                "attention purpose requires attention payload".to_owned(),
            )
        })?;
        attention.validate()?;
    }
    let attention_json = sync
        .attention
        .as_ref()
        .map(|a| serde_json::to_value(a).map(Json))
        .transpose()
        .map_err(|e| OutgoingError::InvalidAttention(e.to_string()))?;
    let due_sys = sync.due_at.map(SystemTime::from);
    let now_sys = SystemTime::from(now);
    let tz = dispatch::parse_zone(zone);
    let day_start_hour = crate::settings::day_start_hour(tx).await?;
    let day_end = crate::day::to_sys(
        crate::day::day_bounds(
            crate::day::person_day(now, tz, day_start_hour),
            tz,
            day_start_hour,
        )
        .1,
    );
    Ok(tx
        .execute(
            SYNC_FOR_ITEM,
            &[
                &item_kind,
                &item_id,
                &sync.title,
                &sync.body,
                &sync.purpose.as_str(),
                &attention_json,
                &due_sys,
                &now_sys,
                &day_end,
                &sync.requeue,
                &sync.promote_blocking,
            ],
        )
        .await?)
}

/// Upgrades an outgoing row's class. Refuses any downgrade (`new_class.rank() < current.rank()`).
pub async fn upgrade_class(
    tx: &Transaction<'_>,
    id: OutgoingId,
    new_class: Class,
) -> Result<bool, OutgoingError> {
    let Some(row) = tx.query_opt(SELECT_CLASS, &[&id.0]).await? else {
        return Ok(false);
    };
    let current = Class::parse(row.get::<_, &str>(0)).unwrap_or(Class::Listed);
    if new_class == current {
        return Ok(false);
    }
    if !can_upgrade(current, new_class) {
        return Err(OutgoingError::ClassDowngradeNotAllowed {
            from: current,
            to: new_class,
        });
    }
    tx.execute(UPDATE_CLASS, &[&id.0, &new_class.as_str()])
        .await?;
    Ok(true)
}

/// Marks unsent (`pending` or `held`) outgoing rows for `(item_kind, item_id)` as `dropped`
/// when the person views, answers, or closes the item.
pub async fn drop_for_item(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_id: &str,
) -> Result<u64, StoreError> {
    Ok(tx.execute(DROP_FOR_ITEM, &[&item_kind, &item_id]).await?)
}

/// [`drop_for_item`] for an item of any kind, which may have several open `reach_out` rows. Turning World off drops those
/// too, so this takes the events lock before the first (`0380_world_switch.sql`).
pub async fn drop_seen(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_id: &str,
) -> Result<u64, StoreError> {
    tx.execute(crate::events::LOCK, &[]).await?;
    drop_for_item(tx, item_kind, item_id).await
}

/// Drops pending or held outgoing rows matching the exact `once_key` without touching other rows
/// of the same item (used when a one-time follow-up version is superseded or cancelled).
pub async fn drop_by_once_key(tx: &Transaction<'_>, once_key: &str) -> Result<u64, StoreError> {
    Ok(tx.execute(DROP_BY_ONCE_KEY, &[&once_key]).await?)
}

/// Marks unsent conversation or `reach_out` outgoing rows for `agent` as `dropped` when the
/// person sends a message in that agent's chat.
pub async fn drop_for_agent_talk(tx: &Transaction<'_>, agent: &str) -> Result<u64, StoreError> {
    // Before the first of several `reach_out` rows, as in `drop_seen`.
    tx.execute(crate::events::LOCK, &[]).await?;
    Ok(tx.execute(DROP_FOR_AGENT_TALK, &[&agent]).await?)
}

/// Upgrades a pending/held todo outgoing row's kind from `question` to `approval` when
/// `todo_approval` attaches an approval payload in the same transaction.
pub async fn mark_todo_approval(tx: &Transaction<'_>, todo_id: Uuid) -> Result<u64, StoreError> {
    Ok(tx.execute(MARK_APPROVAL, &[&todo_id.to_string()]).await?)
}

/// Reads the person's global `notifications.enabled` switch (defaults to `true` when unset).
pub async fn read_notifications_enabled(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    let rev = crate::settings::settings_revision(tx, None).await?;
    Ok(rev
        .as_ref()
        .is_none_or(|r| notifications_enabled(&r.settings)))
}

/// Persists `notifications.enabled` in `public.settings` using the caller's clock `now`.
/// When turning notifications back on, drops already-due pending/held rows (except future-gated
/// follow-ups) so re-enabling never replays missed alerts or emits a catch-up digest.
pub async fn write_notifications_enabled(
    tx: &Transaction<'_>,
    enabled: bool,
    by: &Value,
    now: DateTime<Utc>,
) -> Result<bool, OutgoingError> {
    let current = crate::settings::settings_revision(tx, None)
        .await?
        .expect("the newest revision always exists: no row is r0");
    let was_enabled = notifications_enabled(&current.settings);
    let patch = json!({ "notifications": { "enabled": enabled } });
    let person = crate::goals::person(tx).await?;
    let areas = crate::world::responsibilities::list_areas(tx).await?;
    let expect = current.etag_with_responsibilities(&person, false, &areas);

    match crate::settings::settings_write(
        tx,
        &expect,
        crate::settings::SettingsEdit::Patch(&patch),
        by,
        false,
    )
    .await?
    {
        crate::settings::SettingsWrite::Written { changes, .. } => {
            if enabled && !was_enabled {
                drop_due_for_reenable(tx, now).await?;
            }
            Ok(!changes.is_empty() || was_enabled != enabled)
        }
        crate::settings::SettingsWrite::Invalid(faults) => {
            let msg = faults
                .into_iter()
                .map(|(p, f)| if p.is_empty() { f } else { format!("{p}: {f}") })
                .collect::<Vec<_>>()
                .join("; ");
            Err(OutgoingError::InvalidDnd(msg))
        }
        crate::settings::SettingsWrite::Stale { .. } => {
            tx.execute(crate::events::LOCK, &[]).await?;
            Err(OutgoingError::InvalidDnd(
                "concurrent settings update; retry".to_owned(),
            ))
        }
    }
}

/// Count of open `now` items excluding `reach_out` (used for the iPhone web app badge).
pub async fn open_now_badge_count(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    Ok(tx.query_one(OPEN_NOW_BADGE, &[]).await?.get(0))
}

pub(crate) fn row_from_pg(row: &Row) -> OutgoingRow {
    let attention = row
        .get::<_, Option<Json<Value>>>(10)
        .and_then(|Json(v)| serde_json::from_value(v).ok());
    let due_at = row
        .get::<_, Option<SystemTime>>(11)
        .map(DateTime::<Utc>::from);
    let deliver_after = row
        .get::<_, Option<SystemTime>>(12)
        .map(DateTime::<Utc>::from);
    let sent_at = row
        .get::<_, Option<SystemTime>>(13)
        .map(DateTime::<Utc>::from);
    let created_at = DateTime::<Utc>::from(row.get::<_, SystemTime>(15));
    let updated_at = DateTime::<Utc>::from(row.get::<_, SystemTime>(16));
    let delivery_kind = if row.len() > 17 {
        row.get::<_, String>(17)
    } else {
        "single".to_owned()
    };
    let delivery_tag = if row.len() > 18 {
        row.get::<_, Option<String>>(18)
    } else {
        None
    };

    OutgoingRow {
        id: OutgoingId(row.get(0)),
        agent: row.get(1),
        kind: Kind::parse(row.get::<_, &str>(2)).unwrap_or(Kind::Notice),
        purpose: Purpose::parse(row.get::<_, &str>(3)).unwrap_or(Purpose::Answer),
        item_kind: row.get(4),
        item_id: row.get(5),
        class: Class::parse(row.get::<_, &str>(6)).unwrap_or(Class::Listed),
        state: State::parse(row.get::<_, &str>(7)).unwrap_or(State::Pending),
        title: row.get(8),
        body: row.get(9),
        attention,
        due_at_rfc3339: due_at.map(dnd::format_rfc3339),
        deliver_after_rfc3339: deliver_after.map(dnd::format_rfc3339),
        sent_at_rfc3339: sent_at.map(dnd::format_rfc3339_micros),
        once_key: row.get(14),
        delivery_kind,
        delivery_tag,
        due_at,
        deliver_after,
        sent_at,
        created_at,
        updated_at,
    }
}

#[cfg(test)]
mod tests;
