//! Notices: one-line agent notifications to the person (never a to-do or card, never touching a goal).

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use crate::memory::channel_notice::{failed_sources, failing_sentence, refused_sign_in};
use crate::outgoing::{self, NewOutgoing, NewRisk, OutgoingError};
use crate::store::{AgentId, StoreError, Transaction};
use crate::text::derived_id;
use crate::{events, goals};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeId(pub Uuid);

const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'notice', $1)";

async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(())
}

async fn event(tx: &Transaction<'_>, id: Uuid) -> Result<(), StoreError> {
    tx.execute(EVENT, &[&id.to_string()]).await?;
    Ok(())
}

async fn lock_exec_event(
    tx: &Transaction<'_>,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
    id: Uuid,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if tx.execute(sql, params).await? == 0 {
        return Ok(false);
    }
    event(tx, id).await?;
    Ok(true)
}

const ADD: &str = "INSERT INTO talk.notices (notice_id, agent, kind, data, sentence, item_id)
    VALUES ($1, $2, $3, $4, $5, $6)";
const ADD_ONCE: &str = "INSERT INTO talk.notices (notice_id, agent, kind, data, sentence, item_id)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (notice_id) DO NOTHING";
const UNCLAIMED: &str = "SELECT n.notice_id, n.kind, n.data, n.item_id,
        (SELECT left(m.content, 300) FROM talk.messages m
             JOIN talk.conversations c ON m.conversation_id = c.conversation_id::text
         WHERE c.agent_id = n.agent AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
         ORDER BY m.message_id DESC LIMIT 1)
    FROM talk.notices n
    WHERE n.agent = $1 AND n.sentence IS NULL";
const TURN_ACTIVE: &str = "SELECT EXISTS (SELECT FROM talk.turns
    WHERE conversation_id = $1 AND state IN ('queued', 'running'))";
const CLAIM: &str = "UPDATE talk.notices SET sentence = ''
    WHERE notice_id = ANY($1) AND sentence IS NULL RETURNING notice_id";
const SAY: &str = "UPDATE talk.notices SET sentence = $2 WHERE notice_id = $1 AND sentence = ''";
const LAST_OWNER_WORDS: &str = "SELECT left(m.content, 300) FROM talk.messages m
         JOIN talk.conversations c ON m.conversation_id = c.conversation_id::text
     WHERE c.agent_id = $1 AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
     ORDER BY m.message_id DESC LIMIT 1";
const READ: &str =
    "UPDATE talk.notices SET read_at = now() WHERE notice_id = $1 AND read_at IS NULL";
/// Aliases target so subquery scans the full table, including same-`at` notices.
const READ_THROUGH: &str = "UPDATE talk.notices AS notice SET read_at = now()
    WHERE notice.read_at IS NULL
      AND notice.at <= (SELECT cursor.at FROM talk.notices AS cursor WHERE cursor.notice_id = $1)
    RETURNING notice.notice_id::text";
const KNOWN: &str = "SELECT FROM talk.notices WHERE notice_id = $1";
/// The notices of refused channel accounts whose alert is still open.
const REFUSALS_ALERTING: &str = "SELECT n.notice_id, n.data ->> 'channel', n.data ->> 'machine'
    FROM talk.notices n JOIN public.outgoing o ON o.item_kind = 'notice' AND o.item_id = n.notice_id::text
    WHERE n.kind = 'channel_failing' AND o.kind = 'risk' AND o.resolved_at IS NULL";
const DESK_SAVED: &str = "UPDATE talk.notices SET read_at = now()
    WHERE kind = 'desk_failing' AND data ->> 'run' = $1 AND read_at IS NULL RETURNING notice_id";

#[derive(Clone, Copy, Debug)]
pub enum Notice<'a> {
    Word(&'a str),
    SecretWrite(&'a Value),
    ToolFailing(&'a Value),
    ChannelFailing(&'a Value),
    ChannelSilent(&'a Value),
    DeskFailing(&'a Value),
}

impl<'a> Notice<'a> {
    fn row(self) -> (&'static str, Option<&'a Value>, Option<&'a str>) {
        match self {
            Notice::Word(sentence) => ("word", None, Some(sentence)),
            Notice::SecretWrite(data) => ("secret_write", Some(data), None),
            Notice::ToolFailing(data) => ("tool_failing", Some(data), None),
            Notice::ChannelFailing(data) => ("channel_failing", Some(data), None),
            Notice::ChannelSilent(data) => ("channel_silent", Some(data), None),
            Notice::DeskFailing(data) => ("desk_failing", Some(data), None),
        }
    }
}

/// Must run in the notice's agent's transaction so RLS exposes the goal and owner messages.
pub(crate) async fn notice_reference(
    transaction: &Transaction<'_>,
    item: Option<Uuid>,
    agent: &AgentId,
) -> Result<String, StoreError> {
    if let Some(goal_id) = item
        && let Some(goal) = goals::session::of_goal(transaction, goals::GoalId(goal_id)).await?
    {
        return Ok(goal.title);
    }
    Ok(transaction
        .query_opt(LAST_OWNER_WORDS, &[&agent.as_str()])
        .await?
        .and_then(|row| row.get::<_, Option<String>>(0))
        .unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    Title(String),
    Words(String),
}

#[derive(Clone, Debug)]
pub struct NoticeOwed {
    pub notice: NoticeId,
    pub agent: AgentId,
    pub kind: String,
    pub data: Value,
    pub reference: Reference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeRead {
    Marked,
    Already,
    Unknown,
}

pub async fn notice_add(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    notice: Notice<'_>,
    item: Option<Uuid>,
) -> Result<NoticeId, StoreError> {
    notice_add_with_id(transaction, agent, NoticeId(Uuid::new_v4()), notice, item).await
}

pub async fn notice_add_with_id(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    id: NoticeId,
    notice: Notice<'_>,
    item: Option<Uuid>,
) -> Result<NoticeId, StoreError> {
    let (kind, data, sentence) = notice.row();
    lock(transaction).await?;
    transaction
        .execute(
            ADD,
            &[&id.0, &agent.as_str(), &kind, &data, &sentence, &item],
        )
        .await?;
    event(transaction, id.0).await?;
    let id_str = id.0.to_string();
    let once_key = format!("notice:{id_str}");
    let title = sentence.unwrap_or(kind);
    let out = outgoing::record(
        transaction,
        NewOutgoing {
            agent: agent.as_str(),
            kind: outgoing::Kind::Notice,
            purpose: Some(outgoing::Purpose::Answer),
            item_kind: Some("notice"),
            item_id: Some(&id_str),
            title,
            body: "",
            attention: None,
            due_at: None,
            deliver_after: None,
            once_key: Some(&once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run: false,
        },
        outgoing::now_utc(),
        "UTC",
    )
    .await;
    if let Err(OutgoingError::Store(err)) = out {
        return Err(err);
    }
    if let Notice::ChannelFailing(data) = notice
        && refused_sign_in(data)
    {
        refusal_alert(transaction, agent, id, data).await?;
    }
    Ok(id)
}

/// Inserts a notice at most once under a deterministic `NoticeId` and records its matching
/// `public.outgoing` row using the caller's `outgoing_kind`, `once_key`, and failure flag.
#[expect(
    clippy::too_many_arguments,
    reason = "maps the notice row and its single outgoing notification record atomically"
)]
pub async fn notice_add_once(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    id: NoticeId,
    notice: Notice<'_>,
    item: Option<Uuid>,
    outgoing_kind: outgoing::Kind,
    once_key: &str,
    zone: &str,
    failed_or_stopped_run: bool,
) -> Result<bool, StoreError> {
    let (kind, data, sentence) = notice.row();
    lock(transaction).await?;
    let inserted = transaction
        .execute(
            ADD_ONCE,
            &[&id.0, &agent.as_str(), &kind, &data, &sentence, &item],
        )
        .await?;
    if inserted == 0 {
        return Ok(false);
    }
    event(transaction, id.0).await?;
    let id_str = id.0.to_string();
    let title = sentence.unwrap_or(kind);
    let out = outgoing::record(
        transaction,
        NewOutgoing {
            agent: agent.as_str(),
            kind: outgoing_kind,
            purpose: Some(outgoing::Purpose::Answer),
            item_kind: Some("notice"),
            item_id: Some(&id_str),
            title,
            body: "",
            attention: None,
            due_at: None,
            deliver_after: None,
            once_key: Some(once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run,
        },
        outgoing::now_utc(),
        zone,
    )
    .await;
    if let Err(OutgoingError::Store(err)) = out {
        return Err(err);
    }
    Ok(true)
}

/// Records an incident that a check of the core confirmed: a notice, which stays in the list whatever the notification
/// switch says, and its alert. `key` names the episode, so finding the same one again adds nothing, also after a restart
/// or once the person has seen it. Answers whether the episode is new.
pub async fn incident_open(
    tx: &Transaction<'_>,
    agent: &AgentId,
    key: &str,
    sentence: &str,
) -> Result<bool, StoreError> {
    let id = incident_id(key);
    let listed = format!("notice:{}", id.0);
    let (word, kind) = (Notice::Word(sentence), outgoing::Kind::Notice);
    if !notice_add_once(tx, agent, id, word, None, kind, &listed, "UTC", false).await? {
        return Ok(false);
    }
    notice_alert(tx, agent, id, key, sentence).await?;
    Ok(true)
}

/// Alerts the person to the confirmed failure `notice` tells of, once for each `key`. Answers whether it is the first
/// time. The caller holds the event lock, as after adding the notice.
pub async fn notice_alert(
    tx: &Transaction<'_>,
    agent: &AgentId,
    notice: NoticeId,
    key: &str,
    title: &str,
) -> Result<bool, StoreError> {
    let item = notice.0.to_string();
    let risk = NewRisk {
        agent: agent.as_str(),
        purpose: outgoing::Purpose::Answer,
        item_kind: Some("notice"),
        item_id: Some(&item),
        title,
        body: "",
        attention: None,
        once_key: Some(key),
    };
    match outgoing::record_risk(tx, risk, outgoing::now_utc()).await {
        Ok(row) => Ok(row.is_some()),
        Err(OutgoingError::Store(error)) => Err(error),
        Err(error) => unreachable!("only an attention payload is refused: {error}"),
    }
}

fn incident_id(key: &str) -> NoticeId {
    NoticeId(derived_id(key.as_bytes()))
}

pub async fn incident_known(tx: &Transaction<'_>, key: &str) -> Result<bool, StoreError> {
    Ok(tx.query_opt(KNOWN, &[&incident_id(key).0]).await?.is_some())
}

/// The failure `key` names is over. Answers whether it was ever recorded.
pub async fn incident_over(tx: &Transaction<'_>, key: &str) -> Result<bool, StoreError> {
    if !incident_known(tx, key).await? {
        return Ok(false);
    }
    notice_over(tx, incident_id(key)).await?;
    Ok(true)
}

/// What `notice` tells of is over: it is read and its alert is withdrawn on every device, both without the person.
/// Nothing changes for one they have already read.
pub async fn notice_over(tx: &Transaction<'_>, notice: NoticeId) -> Result<(), StoreError> {
    lock_exec_event(tx, READ, &[&notice.0], notice.0).await?;
    outgoing::drop_for_item(tx, "notice", &notice.0.to_string()).await?;
    Ok(())
}

/// Alerts to an account that refused a sign-in where one had worked. The last good pass names the failure, so a hold
/// that is lifted and refused again alerts no second time.
async fn refusal_alert(
    tx: &Transaction<'_>,
    agent: &AgentId,
    notice: NoticeId,
    data: &Value,
) -> Result<(), StoreError> {
    let (channel, node) = (&data["channel"], &data["machine"]);
    let sources = failed_sources(tx).await?;
    let source = sources
        .iter()
        .find(|source| *channel == source.channel && *node == source.node);
    let Some((source, good_at)) = source.and_then(|s| Some((s, s.good_at?))) else {
        return Ok(());
    };
    let earlier = refusals_alerting(tx).await?;
    let at = DateTime::<Utc>::from(good_at).timestamp_micros();
    let key = format!("account_refused:{}:{}:{at}", source.channel, source.node);
    if notice_alert(tx, agent, notice, &key, &failing_sentence(data, "")).await? {
        // The account worked between the two failures, though nothing looked at that time.
        for (notice, channel, node) in earlier {
            if channel == source.channel && node == source.node {
                notice_over(tx, notice).await?;
            }
        }
    }
    Ok(())
}

/// Closes the alert of each account that works again. Lifting a hold alone is no recovery.
pub async fn refusals_over(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let open = refusals_alerting(tx).await?;
    if open.is_empty() {
        return Ok(());
    }
    let sources = failed_sources(tx).await?;
    for (notice, channel, node) in open {
        if sources
            .iter()
            .any(|s| s.recovered && s.channel == channel && s.node == node)
        {
            notice_over(tx, notice).await?;
        }
    }
    Ok(())
}

/// Each refused channel account whose alert is still open: its notice, which messenger or mailbox it is, and its node.
async fn refusals_alerting(
    tx: &Transaction<'_>,
) -> Result<Vec<(NoticeId, String, String)>, StoreError> {
    let rows = tx.query(REFUSALS_ALERTING, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| (NoticeId(row.get(0)), row.get(1), row.get(2)))
        .collect())
}

/// Claims owed notices without an event (`''` and `NULL` read identically); skips goals with queued/running turns.
pub async fn notices_owed(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<NoticeOwed>, StoreError> {
    lock(transaction).await?;
    let rows = transaction.query(UNCLAIMED, &[&agent.as_str()]).await?;
    let mut ready = Vec::new();
    let mut ids = Vec::new();
    for row in rows {
        let notice_id: Uuid = row.get(0);
        let item_id: Option<Uuid> = row.get(3);
        let goal = match item_id {
            Some(id) => goals::session::of_goal(transaction, goals::GoalId(id)).await?,
            None => None,
        };
        if let Some(goal) = &goal
            && transaction
                .query_one(TURN_ACTIVE, &[&goal.conversation])
                .await?
                .get::<_, bool>(0)
        {
            continue;
        }
        ids.push(notice_id);
        ready.push(NoticeOwed {
            notice: NoticeId(notice_id),
            agent: agent.clone(),
            kind: row.get(1),
            data: row.get(2),
            reference: match goal {
                Some(goal) => Reference::Title(goal.title),
                None => Reference::Words(row.get::<_, Option<String>>(4).unwrap_or_default()),
            },
        });
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let claimed: std::collections::HashSet<Uuid> = transaction
        .query(CLAIM, &[&ids])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    Ok(ready
        .into_iter()
        .filter(|notice| claimed.contains(&notice.notice.0))
        .collect())
}

pub async fn notice_say(
    tx: &Transaction<'_>,
    notice: NoticeId,
    sentence: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(tx, SAY, &[&notice.0, &sentence], notice.0).await
}

/// Why reading `notice` marked nothing.
async fn known(tx: &Transaction<'_>, notice: NoticeId) -> Result<NoticeRead, StoreError> {
    Ok(if tx.query_opt(KNOWN, &[&notice.0]).await?.is_some() {
        NoticeRead::Already
    } else {
        NoticeRead::Unknown
    })
}

pub async fn notice_read(tx: &Transaction<'_>, notice: NoticeId) -> Result<NoticeRead, StoreError> {
    if !lock_exec_event(tx, READ, &[&notice.0], notice.0).await? {
        return known(tx, notice).await;
    }
    outgoing::seen_for_items(tx, "notice", &[&notice.0.to_string()]).await?;
    Ok(NoticeRead::Marked)
}

/// A run's files reached the Desk, so the notice that said they had not is closed without the person (lina#581).
pub async fn notice_desk_saved(tx: &Transaction<'_>, run: Uuid) -> Result<(), StoreError> {
    lock(tx).await?;
    for row in tx.query(DESK_SAVED, &[&run.to_string()]).await? {
        let nid: Uuid = row.get(0);
        event(tx, nid).await?;
        outgoing::drop_for_item(tx, "notice", &nid.to_string()).await?;
    }
    Ok(())
}

pub async fn notices_read_through(
    tx: &Transaction<'_>,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    lock(tx).await?;
    let read = tx.query(READ_THROUGH, &[&notice.0]).await?;
    if read.is_empty() {
        return known(tx, notice).await;
    }
    event(tx, notice.0).await?;
    let ids: Vec<&str> = read.iter().map(|row| row.get(0)).collect();
    outgoing::seen_for_items(tx, "notice", &ids).await?;
    Ok(NoticeRead::Marked)
}

macro_rules! notice_obj {
    () => {
        "jsonb_build_object('id', notice_id, 'agent', agent, 'kind', kind, 'sentence', coalesce(sentence, ''),
            'data', data, 'item_id', item_id, 'at', extract(epoch FROM at)::bigint, 'read', read_at IS NOT NULL)"
    };
}
const NOTICES_LIST: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM talk.notices WHERE kind <> 'list' ORDER BY at DESC, notice_id DESC LIMIT $1"
);
/// Keyset pagination by `(at, notice_id)` so notices sharing `at` are neither skipped nor repeated.
const NOTICES_BEFORE: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM talk.notices WHERE kind <> 'list' AND (at, notice_id) < (SELECT at, notice_id FROM talk.notices WHERE notice_id = $1) ORDER BY at DESC, notice_id DESC LIMIT $2"
);
const NOTICES_UNREAD: &str = "SELECT count(*) FROM talk.notices WHERE read_at IS NULL";
const NOTICE_ONE: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM talk.notices WHERE notice_id = $1"
);
const NOTICE_ITEM_ID: &str = "SELECT item_id FROM talk.notices WHERE notice_id = $1";
const MAIL_FAILING_NOTICE: &str = "SELECT at, data->>'channel', data->>'machine', data->>'code'
    FROM talk.notices
    WHERE notice_id = $1 AND kind = 'channel_failing' AND data->'held' = 'true'::jsonb
      AND data->>'channel' IS NOT NULL AND data->>'machine' IS NOT NULL AND data->>'code' IS NOT NULL";

pub(crate) async fn notices_list(
    tx: &Transaction<'_>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Option<Vec<Value>>, StoreError> {
    if let Some(id) = before
        && tx.query_opt(KNOWN, &[&id]).await?.is_none()
    {
        return Ok(None);
    }
    let rows = match before {
        Some(id) => tx.query(NOTICES_BEFORE, &[&id, &limit]).await?,
        None => tx.query(NOTICES_LIST, &[&limit]).await?,
    };
    Ok(Some(rows.into_iter().map(|r| r.get(0)).collect()))
}

pub(crate) async fn notices_unread(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    Ok(tx.query_one(NOTICES_UNREAD, &[]).await?.get(0))
}

pub(crate) async fn notice_one(
    tx: &Transaction<'_>,
    id: Uuid,
) -> Result<Option<Value>, StoreError> {
    Ok(tx.query_opt(NOTICE_ONE, &[&id]).await?.map(|r| r.get(0)))
}

pub(crate) async fn notice_item_id(
    tx: &Transaction<'_>,
    notice_id: Uuid,
) -> Result<Option<Option<Uuid>>, StoreError> {
    Ok(tx
        .query_opt(NOTICE_ITEM_ID, &[&notice_id])
        .await?
        .map(|row| row.get(0)))
}

pub(crate) struct MailFailingNotice {
    pub at: std::time::SystemTime,
    pub channel: String,
    pub machine: String,
    pub code: String,
}

pub(crate) async fn mail_failing_notice(
    tx: &Transaction<'_>,
    notice_id: Uuid,
) -> Result<Option<MailFailingNotice>, StoreError> {
    Ok(tx
        .query_opt(MAIL_FAILING_NOTICE, &[&notice_id])
        .await?
        .map(|r| MailFailingNotice {
            at: r.get(0),
            channel: r.get(1),
            machine: r.get(2),
            code: r.get(3),
        }))
}

pub(crate) async fn mail_failing_notice_client(
    client: &tokio_postgres::Client,
    notice_id: Uuid,
) -> Result<Option<MailFailingNotice>, tokio_postgres::Error> {
    Ok(client
        .query_opt(MAIL_FAILING_NOTICE, &[&notice_id])
        .await?
        .map(|r| MailFailingNotice {
            at: r.get(0),
            channel: r.get(1),
            machine: r.get(2),
            code: r.get(3),
        }))
}
