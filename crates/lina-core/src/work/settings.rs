//! Reads of the work settings' revisions. A store with no revision is r0: no time, no author, no base, `{}`.

use serde_json::Value;

use crate::store::{StoreError, Transaction};

const REVISION: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings
    FROM work.settings WHERE rev = $1";

const NEWEST: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings
    FROM work.settings ORDER BY rev DESC LIMIT 1";

/// Each revision in the contract's `AuditLine` shape, newest first.
const HISTORY: &str = "SELECT jsonb_strip_nulls(jsonb_build_object(
        'rev', 'r' || rev, 'at', extract(epoch FROM at)::float8, 'by', by, 'base', 'r' || base,
        'changes', changes, 'rollback_of', 'r' || rollback_of))
    FROM work.settings ORDER BY rev DESC LIMIT $1";

/// One revision of the settings.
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
            settings: Value::Object(Default::default()),
        }
    }
}

/// The revision `rev`, the newest when `rev` is None, or None when no revision has that number.
pub async fn settings_revision(
    transaction: &Transaction<'_>,
    rev: Option<i32>,
) -> Result<Option<SettingsRevision>, StoreError> {
    let row = match rev {
        Some(0) => return Ok(Some(SettingsRevision::start())),
        Some(rev) => transaction.query_opt(REVISION, &[&rev]).await?,
        None => transaction.query_opt(NEWEST, &[]).await?,
    };
    Ok(match row {
        Some(row) => Some(SettingsRevision {
            rev: row.get(0),
            at: row.get(1),
            by: row.get(2),
            base: row.get(3),
            settings: row.get(4),
        }),
        None => rev.is_none().then(SettingsRevision::start),
    })
}

/// The newest `limit` revisions in the contract's `AuditLine` shape, newest first.
pub async fn settings_history(
    transaction: &Transaction<'_>,
    limit: i64,
) -> Result<Vec<Value>, StoreError> {
    Ok(transaction
        .query(HISTORY, &[&limit])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}
