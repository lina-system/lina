//! Forget requests a restored backup predates (lina#2225, lina#1584): what is kept of each beside the backups, and
//! erasing the same things again in the restored store before anyone reads it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::SystemTime;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use super::{ForgetError, OrderedBy, RepoWork, Scope, TargetRef, enqueue_purges, erase};
use crate::channels::intake::{self, Room};
use crate::store::{AgentId, StoreError, Transaction, scope};
use crate::talk::records;

/// One row of the forget ledger: ids and digests, never the text. A channel message also names its room by the
/// messenger's own keys, because a room first read after the backup gets another id in the restored store.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Forgotten {
    pub row: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<Room>,
}

const LEDGER: &str =
    "SELECT to_jsonb(f) - 'forget_id' - 'order_message_id', f.channel_room_id FROM memory.forgotten AS f
    WHERE f.forgotten_at >= $1 ORDER BY f.forget_id";

/// `e` is the ledger row in `$1`.
macro_rules! entry {
    ($sql:literal) => {
        concat!(
            "WITH e AS (SELECT * FROM jsonb_populate_record(NULL::memory.forgotten, $1)) ",
            $sql
        )
    };
}

/// The columns of the ledger's unique index.
const HELD: &str = entry!(
    "SELECT EXISTS (SELECT FROM memory.forgotten AS f, e
        WHERE f.kind = e.kind AND f.target_key = e.target_key
            AND coalesce(f.source_message_id, -1) = coalesce(e.source_message_id, -1)
            AND coalesce(f.content_sha256, '') = coalesce(e.content_sha256, '')
            AND (f.kind NOT IN ('page', 'page_history') OR f.page_id IS NOT DISTINCT FROM e.page_id))"
);
const RECORD: &str = entry!(
    "INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, page_names,
            page_source_through, page_message_through, page_channel_through, span_source_id, span_start, span_end,
            channel_room_id, channel_key, source_keys, earlier_lines, content_sha256, agent_id, person_ref, reason,
            forgotten_at, holder)
        SELECT e.kind, e.target_key, e.source_message_id, e.page_id, e.page_slug, e.page_path, e.page_names,
            e.page_source_through, e.page_message_through, e.page_channel_through, e.span_source_id, e.span_start,
            e.span_end, coalesce($2, e.channel_room_id), e.channel_key, e.source_keys, e.earlier_lines, e.content_sha256,
            e.agent_id, e.person_ref, e.reason, e.forgotten_at, e.holder
        FROM e ON CONFLICT DO NOTHING"
);
/// The rows that erasing the entry again wrote. They get its own time, because what was sent after it may be learned, and
/// its own sources, because the backup can lack some.
const DATED: &str = entry!(
    "UPDATE memory.forgotten AS f
        SET forgotten_at = e.forgotten_at, source_keys = coalesce(e.source_keys, f.source_keys),
            earlier_lines = coalesce(e.earlier_lines, f.earlier_lines)
        FROM e WHERE f.order_message_id IS NULL AND f.forgotten_at = now()"
);

/// Lines keep their ids in a backup.
const EARLIER: &str = entry!("SELECT memory.end_earlier_lines(e.earlier_lines) FROM e");

/// The same fact can have another id in the backup, when a Brain page was indexed or a source extracted again since.
const LINES: &str = entry!(
    "SELECT 'line:' || l.line_id FROM memory.lines AS l, e
        WHERE 'line:' || l.line_id = e.target_key
            OR (l.page_slug = e.page_slug
                AND encode(sha256(convert_to(memory.fold(l.text), 'UTF8')), 'hex') = e.content_sha256
                AND CASE WHEN e.source_message_id IS NULL THEN l.in_file
                    ELSE EXISTS (SELECT FROM memory.line_sources AS s
                        WHERE s.line_id = l.line_id AND s.message_id = e.source_message_id) END)
        ORDER BY l.line_id"
);
/// Forgetting one span erases every span that overlaps it, so the first is enough.
const SPANS: &str = entry!(
    "SELECT 'span:' || s.span_id FROM memory.spans AS s, e
        WHERE s.source_id = e.span_source_id AND s.start_char < e.span_end AND e.span_start < s.end_char
        ORDER BY s.span_id LIMIT 1"
);
const SOURCES: &str = entry!(
    "SELECT e.target_key FROM memory.sources AS s, e WHERE 'source:' || s.source_id = e.target_key"
);
/// A page of the same name with another id is a different page, which the person did not name.
const PAGES: &str = entry!(
    "SELECT 'page:' || e.page_slug FROM e
        WHERE EXISTS (SELECT FROM memory.pages AS p WHERE p.slug = e.page_slug AND p.page_id = e.page_id)
            OR (e.kind = 'page_history' AND NOT EXISTS (SELECT FROM memory.pages AS p WHERE p.slug = e.page_slug)
                AND EXISTS (SELECT FROM memory.forgotten AS f WHERE f.kind = 'page' AND f.page_id = e.page_id))"
);
const PAGE_REPLACED: &str = entry!(
    "SELECT EXISTS (SELECT FROM memory.pages AS p, e WHERE p.slug = e.page_slug AND p.page_id <> e.page_id)"
);
const STYLES: &str = entry!(
    "SELECT e.target_key FROM memory.style_lines AS s, e
        WHERE 'style:' || s.style_id = e.target_key AND s.status <> 'forgotten'"
);
/// A goal's rule is visible to that goal's agent only, so the owner erases it by its id. The trigger on the latest
/// version erases the others.
const RULE: &str = entry!(
    "UPDATE memory.standing_rules AS r SET forgotten_at = now() FROM e
        WHERE r.rule_id::text = e.target_key AND r.forgotten_at IS NULL
            AND r.version = (SELECT max(v.version) FROM memory.standing_rules AS v WHERE v.rule_id = r.rule_id)"
);

/// The forget ledger's rows since `since`, in the order they were made.
pub(crate) async fn ledger(
    tx: &Transaction<'_>,
    since: SystemTime,
) -> Result<Vec<Forgotten>, StoreError> {
    let rows = tx.query(LEDGER, &[&since]).await?;
    let ids: Vec<i64> = rows.iter().filter_map(|r| r.get(1)).collect();
    let rooms = intake::rooms(tx, &ids).await?;
    Ok(rows
        .iter()
        .map(|r| Forgotten {
            row: r.get(0),
            room: r
                .get::<_, Option<i64>>(1)
                .and_then(|id| rooms.get(&id).cloned()),
        })
        .collect())
}

/// Changes with every row the ledger gets.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let sql = "SELECT count(*) || ':' || coalesce(max(forget_id), 0) FROM memory.forgotten";
    Ok(tx.query_one(sql, &[]).await?.get(0))
}

/// Whether the ledger already holds this row.
pub(crate) async fn held(tx: &Transaction<'_>, entry: &Forgotten) -> Result<bool, StoreError> {
    Ok(tx.query_one(HELD, &[&entry.row]).await?.get(0))
}

/// The Brain repository of a store that is put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brain {
    /// It came back with the store, so it has to drop what was forgotten since.
    PutBack,
    /// It stayed as it was and has dropped that already. A page of the same name can have been written since.
    Kept,
}

/// Erases again what `entries` name and the store's own ledger lacks, on the store owner's connection. Answers how
/// many it applied. Anything it cannot erase is an error, so the caller's transaction leaves nothing half applied.
pub(crate) async fn replay(
    tx: &Transaction<'_>,
    entries: &[Forgotten],
    brain: Brain,
) -> Result<usize, ForgetError> {
    let mut work = RepoWork::default();
    let mut applied = 0;
    for entry in entries {
        // Before the ledger is asked: erasing another entry again can have written this row already.
        tx.execute(EARLIER, &[&entry.row]).await?;
        if held(tx, entry).await? {
            continue;
        }
        let room = match &entry.room {
            Some(room) => Some(intake::room_id(tx, room).await?),
            None => None,
        };
        again(tx, entry, room, &mut work).await?;
        tx.execute(RECORD, &[&entry.row, &room]).await?;
        tx.execute(DATED, &[&entry.row]).await?;
        applied += 1;
    }
    scope(tx, &AgentId::new("")).await?;
    if brain == Brain::PutBack {
        enqueue_purges(tx, work).await?;
    }
    Ok(applied)
}

async fn again(
    tx: &Transaction<'_>,
    entry: &Forgotten,
    room: Option<i64>,
    work: &mut RepoWork,
) -> Result<(), ForgetError> {
    let text = |name: &str| entry.row[name].as_str().unwrap_or_default();
    let of = async |sql| found(tx, sql, &[&entry.row]).await;
    let kind = text("kind");
    let targets = match kind {
        "msg" => vec![TargetRef::Message(text("target_key").to_owned())],
        "line" => of(LINES).await?,
        "span" => of(SPANS).await?,
        "source" => of(SOURCES).await?,
        "page" | "page_history" => of(PAGES).await?,
        "style" => of(STYLES).await?,
        "chan" => parsed(intake::stored(tx, text("target_key"), room, text("channel_key")).await?)?,
        "rule" => {
            let key = text("target_key");
            let rule = Uuid::parse_str(key).map_err(|_| {
                ForgetError::refuse(format!("the withdrawn rule {key:?} has no valid id"), false)
            })?;
            // First, because forgetting the rule clears which message it was said in.
            records::forget_rule_calls(tx, rule).await?;
            tx.execute(RULE, &[&entry.row]).await?;
            vec![]
        }
        // The page's own row erases its versions. This row keeps their digests from coming back.
        "refinement" => vec![],
        other => {
            return Err(ForgetError::refuse(
                format!("this program cannot apply a withdrawal of kind {other}"),
                false,
            ));
        }
    };
    let agent = text("agent_id");
    let agent = agent.strip_prefix("agent:").unwrap_or(agent);
    scope(tx, &AgentId::new(if agent == "*" { "" } else { agent })).await?;
    let reach = if kind == "page_history" {
        Scope::PageAndHistory
    } else {
        Scope::Item
    };
    let by = OrderedBy {
        message: None,
        person: text("person_ref"),
        expected_line: None,
    };
    for target in &targets {
        let outcome = erase(tx, target, reach, &by, work).await?;
        // A message or a line newer than the backup is not in it.
        let absent = outcome == "missing" && matches!(target, TargetRef::Message(_));
        if !absent && outcome != "forgotten" && outcome != "already_forgotten" {
            return Err(ForgetError::refuse(
                format!("{} could not be erased again: {outcome}", target.display()),
                false,
            ));
        }
    }
    // The Brain repository of a backup is a little newer than its database, so a page can be in it alone.
    if targets.is_empty()
        && kind.starts_with("page")
        && let (Some(page), Some(path)) = (
            entry.row["page_id"].as_i64(),
            entry.row["page_path"].as_str(),
        )
        && !tx
            .query_one(PAGE_REPLACED, &[&entry.row])
            .await?
            .get::<_, bool>(0)
    {
        work.purged_pages
            .push((page, Some(path.to_owned()), reach == Scope::PageAndHistory));
    }
    Ok(())
}

async fn found(
    tx: &Transaction<'_>,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<TargetRef>, ForgetError> {
    parsed(
        tx.query(sql, params)
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect(),
    )
}

fn parsed(targets: Vec<String>) -> Result<Vec<TargetRef>, ForgetError> {
    targets
        .iter()
        .map(|t| TargetRef::parse(t).map_err(|message| ForgetError::refuse(message, false)))
        .collect()
}
