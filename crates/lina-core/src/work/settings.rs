//! The work settings' revisions: their reads, and [`settings_write`], the only writer of `work.settings`. A store with
//! no revision is r0: no time, no author, no base, `{}`.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use super::lock;
use super::settings_check::check;
use crate::store::{StoreError, Transaction};

const REVISION: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings
    FROM work.settings WHERE rev = $1";

const NEWEST: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings
    FROM work.settings ORDER BY rev DESC LIMIT 1";

/// The settings before revision $1: r0's `{}` when there is no row below it.
const PREVIOUS: &str =
    "SELECT settings FROM work.settings WHERE rev < $1 ORDER BY rev DESC LIMIT 1";

/// Returns the row as the store holds it, so the ETag of the answer is the ETag of the next read.
const INSERT: &str = "INSERT INTO work.settings (rev, by, base, settings, changes, rollback_of)
    VALUES ($1, $2, $3, $4, $5, $6)
    RETURNING rev, extract(epoch FROM at)::float8, by, base, settings";

const EVENT: &str = "INSERT INTO memory.events (source, kind, id) VALUES ('settings', $1, $2)";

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
            settings: Value::Object(Map::new()),
        }
    }

    fn from_row(row: &Row) -> Self {
        Self {
            rev: row.get(0),
            at: row.get(1),
            by: row.get(2),
            base: row.get(3),
            settings: row.get(4),
        }
    }

    /// The revision and a hash of its settings, so a read of a revision that changed nothing is 304 and a write
    /// names the revision it was made on.
    pub fn etag(&self) -> String {
        self.etag_with(None, None, false)
    }

    pub fn etag_with(
        &self,
        front_agent: Option<&str>,
        name: Option<&str>,
        picture: bool,
    ) -> String {
        let mut hasher = DefaultHasher::new();
        self.settings.to_string().hash(&mut hasher);
        if front_agent.is_some() || name.is_some() || picture {
            front_agent.hash(&mut hasher);
            name.hash(&mut hasher);
            picture.hash(&mut hasher);
        }
        format!("\"r{}-{:016x}\"", self.rev, hasher.finish())
    }
}

/// A change of the settings.
#[derive(Clone, Copy)]
pub enum SettingsEdit<'a> {
    /// An RFC 7396 merge patch on the newest settings.
    Patch(&'a Value),
    /// The settings of the revision before the newest, so a second rollback undoes the first.
    Rollback,
}

pub enum SettingsWrite {
    /// The new revision and its changes; the newest revision and no changes when the edit changed nothing.
    Written {
        revision: SettingsRevision,
        changes: Vec<Value>,
        etag: String,
    },
    /// `expect` is not the newest revision's ETag; this is the newest and its tag.
    Stale {
        revision: SettingsRevision,
        etag: String,
    },
    /// The settings would not be valid: (dotted path, message) for each fault.
    Invalid(Vec<(String, String)>),
}

/// The revision `rev`, the newest when `rev` is None, or None when no revision has that number.
pub async fn settings_revision(
    transaction: &Transaction<'_>,
    rev: Option<i32>,
) -> Result<Option<SettingsRevision>, StoreError> {
    match rev {
        Some(0) => Ok(Some(SettingsRevision::start())),
        Some(rev) => Ok(transaction
            .query_opt(REVISION, &[&rev])
            .await?
            .as_ref()
            .map(SettingsRevision::from_row)),
        None => newest(transaction).await.map(Some),
    }
}

async fn newest(transaction: &Transaction<'_>) -> Result<SettingsRevision, StoreError> {
    Ok(transaction
        .query_opt(NEWEST, &[])
        .await?
        .as_ref()
        .map_or_else(SettingsRevision::start, SettingsRevision::from_row))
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

/// Makes `edit` on the newest settings when `expect` is their ETag, written by `by` (the contract's `By`), as a new
/// revision with one `settings` event, unless it changes nothing.
pub async fn settings_write(
    transaction: &Transaction<'_>,
    expect: &str,
    edit: SettingsEdit<'_>,
    by: &Value,
    picture: bool,
) -> Result<SettingsWrite, StoreError> {
    lock(transaction).await?;
    let newest = newest(transaction).await?;
    let person = super::read::person(transaction).await?;
    let etag = newest.etag_with(
        person.front_agent.as_deref(),
        person.name.as_deref(),
        picture,
    );
    if expect != etag {
        return Ok(SettingsWrite::Stale {
            revision: newest,
            etag,
        });
    }
    let mut by = by.clone();
    let (settings, rollback_of, kind) = match edit {
        SettingsEdit::Patch(patch) => {
            let mut settings = newest.settings.clone();
            merge(&mut settings, patch);
            (settings, None, "revised")
        }
        SettingsEdit::Rollback if newest.rev == 0 => {
            let fault = (String::new(), "no revision to roll back yet".to_owned());
            return Ok(SettingsWrite::Invalid(vec![fault]));
        }
        SettingsEdit::Rollback => {
            let previous = transaction.query_opt(PREVIOUS, &[&newest.rev]).await?;
            let settings = previous.map_or_else(|| json!({}), |row| row.get(0));
            if let Some(by) = by.as_object_mut() {
                by.insert("kind".to_owned(), json!("rollback"));
            }
            (settings, Some(newest.rev), "rolled_back")
        }
    };
    let faults = check(&settings);
    if !faults.is_empty() {
        return Ok(SettingsWrite::Invalid(faults));
    }
    let changes = changes(&newest.settings, &settings);
    if changes.is_empty() {
        return Ok(SettingsWrite::Written {
            revision: newest,
            changes,
            etag,
        });
    }
    let rev = newest.rev + 1;
    let row = transaction
        .query_one(
            INSERT,
            &[
                &rev,
                &by,
                &newest.rev,
                &settings,
                &Json(&changes),
                &rollback_of,
            ],
        )
        .await?;
    transaction
        .execute(EVENT, &[&kind, &format!("r{rev}")])
        .await?;
    let revision = SettingsRevision::from_row(&row);
    let etag = revision.etag_with(
        person.front_agent.as_deref(),
        person.name.as_deref(),
        picture,
    );
    Ok(SettingsWrite::Written {
        revision,
        changes,
        etag,
    })
}

/// RFC 7396: an object merges key by key, null removes a key, anything else replaces the target whole.
fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        patch.clone_into(target);
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(target) = target else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            target.shift_remove(key);
        } else {
            merge(target.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// One `{path, from, to}` for each leaf that differs, by dotted path; a list or an empty object is one leaf. The
/// paths of `old` come first, in its order, then the new ones.
fn changes(old: &Value, new: &Value) -> Vec<Value> {
    // Leaves are matched by their keys, not by the dotted path: a key may hold a dot.
    let (before, after) = (leaves(old), leaves(new));
    let was: HashMap<&[&str], &Value> = before
        .iter()
        .map(|(path, value)| (path.as_slice(), *value))
        .collect();
    let is: HashMap<&[&str], &Value> = after
        .iter()
        .map(|(path, value)| (path.as_slice(), *value))
        .collect();
    let added = after
        .iter()
        .map(|(path, _)| path.as_slice())
        .filter(|path| !was.contains_key(path));
    before
        .iter()
        .map(|(path, _)| path.as_slice())
        .chain(added)
        .filter_map(|path| {
            let (from, to) = (was.get(path), is.get(path));
            (from != to).then(|| json!({"path": path.join("."), "from": from, "to": to}))
        })
        .collect()
}

fn leaves(value: &Value) -> Vec<(Vec<&str>, &Value)> {
    fn walk<'a>(value: &'a Value, path: Vec<&'a str>, out: &mut Vec<(Vec<&'a str>, &'a Value)>) {
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                for (key, value) in fields {
                    walk(value, [path.as_slice(), &[key.as_str()]].concat(), out);
                }
            }
            _ if !path.is_empty() => out.push((path, value)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, Vec::new(), &mut out);
    out
}
