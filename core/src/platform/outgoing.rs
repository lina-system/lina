//! Single outgoing notification record (`public.outgoing`), pacing, required purposes, and the one
//! notification switch (lina#177).

pub mod classify;
pub mod clock;
pub mod dispatch;
pub mod pacing;

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::store::{Store, StoreError, Transaction};

pub use classify::{ClassifyInput, can_upgrade, classify, counts_for_badge, interruption_level};
pub(crate) use dispatch::suppress;
pub use dispatch::{
    DISPATCH_TICK, DigestEntry, DispatchBatch, Released, dispatch_due, notifications_enabled,
    released_since,
};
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
    #[error("invalid notification settings: {0}")]
    InvalidSettings(String),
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
        state = CASE WHEN $3 AND seen_at IS NULL THEN 'pending' ELSE state END,
        updated_at = $1
    WHERE resolved_at IS NULL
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
            WHEN state IN ('sent', 'dropped')
                 AND seen_at IS NULL
                 AND class = 'later'
                 AND kind IN ('question', 'approval', 'hand_over')
                 AND $7::timestamptz IS NOT NULL
                 AND $7::timestamptz < $9::timestamptz
            THEN 'pending'
            ELSE state
        END,
        seen_at = CASE WHEN $10 THEN NULL ELSE seen_at END,
        resolved_at = CASE WHEN $10 THEN NULL ELSE resolved_at END,
        delivery_kind = CASE WHEN $10 THEN 'single' ELSE delivery_kind END,
        delivery_tag = CASE WHEN $10 THEN NULL ELSE delivery_tag END,
        updated_at = $8
    WHERE item_kind = $1
      AND item_id = $2
      AND (resolved_at IS NULL OR $10)";

const SELECT_CLASS: &str = "SELECT class FROM public.outgoing WHERE id = $1";
const UPDATE_CLASS: &str =
    "UPDATE public.outgoing SET class = $2, updated_at = now() WHERE id = $1";

const DROP_FOR_ITEMS: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        resolved_at = now(),
        updated_at = now()
    WHERE item_kind = $1 AND item_id = ANY($2) AND resolved_at IS NULL
    RETURNING class, kind";

const REOPEN_FOR_ITEM: &str = "UPDATE public.outgoing
    SET resolved_at = NULL, seen_at = coalesce(seen_at, now()), updated_at = now()
    WHERE item_kind = $1 AND item_id = $2 AND resolved_at IS NOT NULL
      AND kind IN ('question', 'approval', 'hand_over')
    RETURNING class, kind";

const UNRESOLVED_TODOS: &str = "SELECT DISTINCT item_id FROM public.outgoing
    WHERE item_kind = 'todo' AND item_id IS NOT NULL AND resolved_at IS NULL";

/// What the person can answer stays open once seen, so the icon counts it until its item is over. Nothing ends any other
/// row, so seeing it does.
const SEEN_FOR_ITEMS: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        seen_at = now(),
        resolved_at = CASE WHEN kind IN ('question', 'approval', 'hand_over') THEN NULL ELSE now() END,
        updated_at = now()
    WHERE item_kind = $1 AND item_id = ANY($2) AND seen_at IS NULL AND resolved_at IS NULL
    RETURNING CASE WHEN resolved_at IS NULL THEN 'listed' ELSE class END, kind, sent_at IS NOT NULL";

const UNSEEN: &str = "SELECT EXISTS (SELECT FROM public.outgoing
    WHERE item_kind = $1 AND item_id = ANY($2) AND seen_at IS NULL AND resolved_at IS NULL)";

const OTHERS: &str = "SELECT EXISTS (SELECT FROM public.outgoing
    WHERE item_kind = $1 AND item_id <> $2 AND resolved_at IS NULL)";
const END_OTHERS: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        resolved_at = now(),
        updated_at = now()
    WHERE item_kind = $1 AND item_id <> $2 AND resolved_at IS NULL
    RETURNING class, kind";

const EVENT_COUNTED: &str =
    "INSERT INTO public.events (source, kind, id) VALUES ('outgoing', 'counted', $1)";

const DROP_BY_ONCE_KEY: &str = "UPDATE public.outgoing
    SET state = 'dropped',
        resolved_at = now(),
        updated_at = now()
    WHERE once_key = $1 AND state IN ('pending', 'held')";

const OPEN_FOR_AGENT_TALK: &str = "SELECT id FROM public.outgoing
    WHERE agent = $1
      AND (item_kind = 'conversation' OR kind = 'reach_out')
      AND resolved_at IS NULL";
const DROP_OPEN: &str = "UPDATE public.outgoing
    SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
        resolved_at = now(),
        updated_at = now()
    WHERE id = $1 AND resolved_at IS NULL";

const MARK_APPROVAL: &str = "UPDATE public.outgoing
    SET kind = 'approval', updated_at = now()
    WHERE item_kind = 'todo' AND item_id = $1 AND state IN ('pending', 'held')";

/// The open `now` rows, each with its to-do if it is about one.
const OPEN_NOW: &str = "SELECT CASE WHEN item_kind = 'todo' THEN item_id END
    FROM public.outgoing
    WHERE class = 'now' AND kind <> 'reach_out' AND resolved_at IS NULL";

/// Records a non-risk outgoing notification inside the caller's transaction.
///
/// Enforces all four purpose invariants, mid-run blocking, single-acknowledgement cap,
/// core-only `risk` guard, single classification table, and `once_key` deduplication. A `reach_out`
/// is refused while the owner's World switch is off (`0427_world_switch.sql` drops those still open).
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
/// earlier in `zone` to `now`. With `deliver`, a row a digest already named, or one a silence took back, re-enters
/// `pending` for a single urgent delivery; without it, or once the person has seen the item, only the class rises.
/// Strictly upgrade-only.
pub async fn promote_due_today(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: &str,
    deliver: bool,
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
        .query(PROMOTE_DUE_TODAY, &[&now_sys, &day_end, &deliver])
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

/// Ends the open outgoing rows for `(item_kind, item_id)` when the item is answered, withdrawn or closed: an unsent one
/// is `dropped`, the notice of a sent one is withdrawn, and the icon stops counting it. The caller holds the event lock.
pub async fn drop_for_item(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_id: &str,
) -> Result<u64, StoreError> {
    let ended = tx
        .query(DROP_FOR_ITEMS, &[&item_kind, &[item_id].as_slice()])
        .await?;
    recounted(tx, &ended).await
}

/// The person's answer to `(item_kind, item_id)` was taken back, so it waits again and the icon counts it. They have
/// seen it, so nothing is sent until it is asked again. The caller holds the event lock.
pub(crate) async fn reopen_for_item(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_id: &str,
) -> Result<u64, StoreError> {
    let open = tx.query(REOPEN_FOR_ITEM, &[&item_kind, &item_id]).await?;
    recounted(tx, &open).await
}

/// The to-dos that rows are still open for.
pub(crate) async fn unresolved_todos(tx: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    let rows = tx.query(UNRESOLVED_TODOS, &[]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Ends the rows of to-dos that are over. A store function can close one without [`drop_for_item`], as when a proposal
/// is withdrawn. The caller holds the event lock.
pub(crate) async fn end_closed_todos(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let closed = crate::goals::todos_closed(tx, &unresolved_todos(tx).await?).await?;
    if !closed.is_empty() {
        tx.execute(DROP_FOR_ITEMS, &[&"todo", &closed]).await?;
        // Told even when the count stays: the notice of a sent row is still to be withdrawn.
        event_counted(tx).await?;
    }
    Ok(())
}

/// The person saw items of one kind: nothing about them is sent any more, and what was sent is withdrawn. A question, an
/// approval or a hand-over still counts on the icon until [`drop_for_item`] ends it; anything else is over.
pub async fn seen_for_items(
    tx: &Transaction<'_>,
    item_kind: &str,
    item_ids: &[&str],
) -> Result<u64, StoreError> {
    // Every read of an item comes here, so the lock waits until there is a row to change. It comes before the row, as in
    // the dispatcher, so the two never wait for each other.
    if !tx
        .query_one(UNSEEN, &[&item_kind, &item_ids])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(0);
    }
    tx.execute(crate::events::LOCK, &[]).await?;
    let seen = tx.query(SEEN_FOR_ITEMS, &[&item_kind, &item_ids]).await?;
    // Told even when the count stays: the notice of a sent row is still to be withdrawn or updated.
    if seen.iter().any(|row| counted(row) || row.get(2)) {
        event_counted(tx).await?;
    }
    Ok(seen.len() as u64)
}

/// Ends the open rows of `item_kind` about any item but `current`, for an alert that no screen opens and that is true
/// only for its own time.
pub async fn end_others(
    tx: &Transaction<'_>,
    item_kind: &str,
    current: &str,
) -> Result<u64, StoreError> {
    if !tx
        .query_one(OTHERS, &[&item_kind, &current])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(0);
    }
    tx.execute(crate::events::LOCK, &[]).await?;
    let ended = tx.query(END_OTHERS, &[&item_kind, &current]).await?;
    recounted(tx, &ended).await
}

/// The number of `rows` (class, kind) an update changed, after telling the clients when that changed the icon's count.
async fn recounted(tx: &Transaction<'_>, rows: &[Row]) -> Result<u64, StoreError> {
    if rows.iter().any(counted) {
        event_counted(tx).await?;
    }
    Ok(rows.len() as u64)
}

/// Whether a row (class, kind) is one the icon counts.
pub(crate) fn counted(row: &Row) -> bool {
    match (Class::parse(row.get(0)), Kind::parse(row.get(1))) {
        (Some(class), Some(kind)) => counts_for_badge(kind, class),
        _ => false,
    }
}

/// Tells the clients that the number of open `now` items changed, and the push sender that a sent row is seen or over,
/// where nothing else does. The caller holds the event lock.
pub(crate) async fn event_counted(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let count = open_now_badge_count(tx).await?;
    tx.execute(EVENT_COUNTED, &[&count.to_string()]).await?;
    Ok(())
}

/// Drops pending or held outgoing rows matching the exact `once_key` without touching other rows
/// of the same item (used when a one-time follow-up version is superseded or cancelled).
pub async fn drop_by_once_key(tx: &Transaction<'_>, once_key: &str) -> Result<u64, StoreError> {
    Ok(tx.execute(DROP_BY_ONCE_KEY, &[&once_key]).await?)
}

/// Marks unsent conversation or `reach_out` outgoing rows for `agent` as `dropped` when the
/// person sends a message in that agent's chat.
///
/// The message waits for this, so it does not take the events lock. Each row is dropped in a transaction of its own:
/// one that never holds a row while it waits for another cannot deadlock with what changes several of them, such as the
/// dispatcher or turning World off. A row written after the open ones are listed is not dropped, so it can still go out.
pub async fn drop_for_agent_talk(store: &Store, agent: &str) -> Result<u64, StoreError> {
    let open = store
        .shared(async |tx| Ok(tx.query(OPEN_FOR_AGENT_TALK, &[&agent]).await?))
        .await?;
    // A row that cannot be dropped keeps none of the others open.
    let mut dropped = Ok(0);
    for row in open {
        let id: Uuid = row.get(0);
        let one = store
            .shared(async |tx| Ok(tx.execute(DROP_OPEN, &[&id]).await?))
            .await;
        dropped = dropped.and_then(|n| one.map(|m| n + m));
    }
    dropped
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

/// Turns notifications on or off for every delivery and class, and returns whether that changed anything. Nothing from
/// before the change is sent after it, in either direction. The app, the API and core tools all write this one value.
pub async fn write_notifications_enabled(
    tx: &Transaction<'_>,
    enabled: bool,
    by: &Value,
    now: DateTime<Utc>,
) -> Result<bool, OutgoingError> {
    // Read under the lock settings_write takes, so two writers do not meet.
    tx.execute(crate::events::LOCK, &[]).await?;
    let current = crate::settings::settings_revision(tx, None)
        .await?
        .expect("the newest revision always exists: no row is r0");
    if notifications_enabled(&current.settings) == enabled {
        return Ok(false);
    }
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
        crate::settings::SettingsWrite::Written { .. } => {
            let zone = crate::goals::drive::person_zone_in_tx(tx).await?;
            suppress(tx, now, &zone).await?;
            Ok(true)
        }
        crate::settings::SettingsWrite::Invalid(faults) => {
            let msg = faults
                .into_iter()
                .map(|(p, f)| if p.is_empty() { f } else { format!("{p}: {f}") })
                .collect::<Vec<_>>()
                .join("; ");
            Err(OutgoingError::InvalidSettings(msg))
        }
        // The ETag also covers the person's names, which another writer can change without this lock.
        crate::settings::SettingsWrite::Stale { .. } => Err(OutgoingError::InvalidSettings(
            "concurrent settings update; retry".to_owned(),
        )),
    }
}

/// Count of open `now` items for the iPhone web app badge ([`counts_for_badge`]). A to-do its agent still holds back is
/// not in the person's list, so it is not counted before it is shown.
pub async fn open_now_badge_count(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    let rows = tx.query(OPEN_NOW, &[]).await?;
    let todos: Vec<Option<&str>> = rows.iter().map(|row| row.get(0)).collect();
    let named: Vec<&str> = todos.iter().flatten().copied().collect();
    let hidden = crate::goals::todos_hidden(tx, &named).await?;
    let shown = todos
        .iter()
        .filter(|todo| todo.is_none_or(|id| !hidden.contains(id)));
    Ok(i64::try_from(shown.count()).expect("a count of rows fits"))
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
        due_at_rfc3339: due_at.map(clock::format_rfc3339),
        deliver_after_rfc3339: deliver_after.map(clock::format_rfc3339),
        sent_at_rfc3339: sent_at.map(clock::format_rfc3339_micros),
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
