//! Settings revisions and ETag-guarded merge/rollback writes.

mod check;

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::events;
use crate::goals::{Person, person};
use crate::store::{StoreError, Transaction};
use check::check;

pub(crate) const BUILT_IN_RUNNER: &str = crate::goals::node_tools::ENGINE;
pub(crate) const PRIOR_RUNNER: &str = "claude";

const REVISION: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings FROM public.settings WHERE rev = $1";
const NEWEST: &str = "SELECT rev, extract(epoch FROM at)::float8, by, base, settings FROM public.settings ORDER BY rev DESC LIMIT 1";
const PREVIOUS: &str =
    "SELECT settings FROM public.settings WHERE rev < $1 ORDER BY rev DESC LIMIT 1";
const INSERT: &str = "INSERT INTO public.settings (rev, by, base, settings, changes, rollback_of)
    VALUES ($1, $2, $3, $4, $5, $6)
    RETURNING rev, extract(epoch FROM at)::float8, by, base, settings";
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('settings', $1, $2)";
const HISTORY: &str = "SELECT jsonb_strip_nulls(jsonb_build_object(
        'rev', 'r' || rev, 'at', extract(epoch FROM at)::float8, 'by', by, 'base', 'r' || base,
        'changes', changes, 'rollback_of', 'r' || rollback_of))
    FROM public.settings ORDER BY rev DESC LIMIT $1";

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

    pub fn etag(&self) -> String {
        self.etag_with(&Person::default(), false)
    }

    pub fn etag_with(&self, person: &Person, picture: bool) -> String {
        let mut hasher = DefaultHasher::new();
        self.settings.to_string().hash(&mut hasher);
        let Person {
            lina_agent,
            watch_agent,
            name,
        } = person;
        if lina_agent.is_some() || watch_agent.is_some() || name.is_some() || picture {
            lina_agent.hash(&mut hasher);
            name.hash(&mut hasher);
            picture.hash(&mut hasher);
            watch_agent.hash(&mut hasher);
        }
        format!("\"r{}-{:016x}\"", self.rev, hasher.finish())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelChoice {
    pub(crate) model: String,
    pub(crate) reasoning_effort: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelReaderConfig {
    pub item: String,
    pub field: Option<String>,
    pub account: Option<String>,
    #[serde(default)]
    pub shared_mailboxes: Vec<String>,
}

pub(crate) fn is_calendar_id(id: &str) -> bool {
    !id.is_empty()
        && !id.eq_ignore_ascii_case("primary")
        && !matches!(id, "." | ".." | "events")
        && !id.contains(['/', '\\'])
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelReadersConfig {
    pub calendar: Option<ChannelReaderConfig>,
    pub discord: Option<ChannelReaderConfig>,
    pub mail: Option<ChannelReaderConfig>,
    pub slack: Option<ChannelReaderConfig>,
}

#[derive(Clone, Copy)]
pub enum SettingsEdit<'a> {
    Patch(&'a Value),
    ModelUses(&'a Value),
    Rollback,
}

pub enum SettingsWrite {
    Written {
        revision: SettingsRevision,
        changes: Vec<Value>,
        etag: String,
    },
    Stale {
        revision: SettingsRevision,
        etag: String,
    },
    Invalid(Vec<(String, String)>),
}

pub async fn settings_revision(
    tx: &Transaction<'_>,
    rev: Option<i32>,
) -> Result<Option<SettingsRevision>, StoreError> {
    match rev {
        Some(0) => Ok(Some(SettingsRevision::start())),
        Some(rev) => Ok(tx
            .query_opt(REVISION, &[&rev])
            .await?
            .as_ref()
            .map(SettingsRevision::from_row)),
        None => newest(tx).await.map(Some),
    }
}

async fn newest(tx: &Transaction<'_>) -> Result<SettingsRevision, StoreError> {
    Ok(tx
        .query_opt(NEWEST, &[])
        .await?
        .as_ref()
        .map_or_else(SettingsRevision::start, SettingsRevision::from_row))
}

pub(crate) async fn goal_model(tx: &Transaction<'_>) -> Result<Option<ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let goal = &current.settings["model_uses"]["goal"];
    Ok(serde_json::from_value(goal.clone()).ok())
}

pub(crate) async fn subagent_models(
    tx: &Transaction<'_>,
) -> Result<BTreeMap<String, ModelChoice>, StoreError> {
    let current = newest(tx).await?;
    let sizes = &current.settings["model_uses"]["subagent"];
    Ok(serde_json::from_value(sizes.clone()).unwrap_or_default())
}

/// The optional daily alert on prompt-cache breaks (lina#20): off unless the person turns it on, and then sent once a
/// day when the day's known rewrite cost passes the threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CacheBreakAlert {
    pub enabled: bool,
    pub threshold_micro_usd: u64,
}

impl Default for CacheBreakAlert {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_micro_usd: 16_000,
        }
    }
}

pub async fn cache_break_alert(tx: &Transaction<'_>) -> Result<CacheBreakAlert, StoreError> {
    let current = newest(tx).await?;
    Ok(serde_json::from_value(current.settings["cache_break_alert"].clone()).unwrap_or_default())
}

pub async fn channel_readers(
    tx: &Transaction<'_>,
) -> Result<(i32, BTreeMap<String, bool>, ChannelReadersConfig), StoreError> {
    let current = newest(tx).await?;
    let channels = serde_json::from_value(current.settings["channels"].clone()).unwrap_or_default();
    let readers =
        serde_json::from_value(current.settings["channel_readers"].clone()).unwrap_or_default();
    Ok((current.rev, channels, readers))
}

pub async fn intake_config(
    tx: &Transaction<'_>,
) -> Result<crate::intake::IntakeConfig, StoreError> {
    let current = newest(tx).await?;
    let raw = &current.settings["intake"];
    if raw.is_null() {
        return Ok(crate::intake::IntakeConfig::default());
    }
    Ok(serde_json::from_value(raw.clone()).unwrap_or_default())
}

pub async fn settings_history(tx: &Transaction<'_>, limit: i64) -> Result<Vec<Value>, StoreError> {
    Ok(tx
        .query(HISTORY, &[&limit])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub async fn settings_write(
    tx: &Transaction<'_>,
    expect: &str,
    edit: SettingsEdit<'_>,
    by: &Value,
    picture: bool,
) -> Result<SettingsWrite, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let newest = newest(tx).await?;
    let person = person(tx).await?;
    let etag = newest.etag_with(&person, picture);
    if expect != etag {
        return Ok(SettingsWrite::Stale {
            revision: newest,
            etag,
        });
    }
    let mut by = by.clone();
    let (settings, rollback_of, kind) = match edit {
        SettingsEdit::Patch(patch) => {
            if patch.get("model_uses").is_some() {
                return Ok(SettingsWrite::Invalid(vec![(
                    "model_uses".into(),
                    "use PATCH /settings/models/uses to change model choices".into(),
                )]));
            }
            let mut settings = newest.settings.clone();
            merge(&mut settings, patch);
            (settings, None, "revised")
        }
        SettingsEdit::ModelUses(patch) => {
            let mut settings = newest.settings.clone();
            let uses = &mut settings["model_uses"];
            merge(uses, patch);
            if uses["subagent"].as_object().is_some_and(Map::is_empty) {
                uses.as_object_mut().unwrap().shift_remove("subagent");
            }
            if uses.as_object().is_some_and(Map::is_empty) {
                settings.as_object_mut().unwrap().shift_remove("model_uses");
            }
            (settings, None, "revised")
        }
        SettingsEdit::Rollback if newest.rev == 0 => {
            return Ok(SettingsWrite::Invalid(vec![(
                String::new(),
                "no revision to roll back yet".to_owned(),
            )]));
        }
        SettingsEdit::Rollback => {
            let settings = tx
                .query_opt(PREVIOUS, &[&newest.rev])
                .await?
                .map(|row| row.get(0))
                .unwrap_or_else(|| json!({}));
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
    let row = tx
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
    tx.execute(EVENT, &[&kind, &format!("r{rev}")]).await?;
    let revision = SettingsRevision::from_row(&row);
    let etag = revision.etag_with(&person, picture);
    Ok(SettingsWrite::Written {
        revision,
        changes,
        etag,
    })
}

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

fn leaves_map<'a>(items: &'a [(Vec<&'a str>, &'a Value)]) -> HashMap<&'a [&'a str], &'a Value> {
    items.iter().map(|(p, v)| (p.as_slice(), *v)).collect()
}

fn changes(old: &Value, new: &Value) -> Vec<Value> {
    // Leaves are matched by key slices, not dotted paths, because a key may contain a dot.
    let (before, after) = (leaves(old), leaves(new));
    let (was, is) = (leaves_map(&before), leaves_map(&after));
    before
        .iter()
        .map(|(p, _)| p.as_slice())
        .chain(
            after
                .iter()
                .map(|(p, _)| p.as_slice())
                .filter(|p| !was.contains_key(p)),
        )
        .filter_map(|p| {
            let (from, to) = (was.get(p), is.get(p));
            (from != to).then(|| json!({"path": p.join("."), "from": from, "to": to}))
        })
        .collect()
}

fn leaves(value: &Value) -> Vec<(Vec<&str>, &Value)> {
    fn walk<'a>(
        value: &'a Value,
        path: &mut Vec<&'a str>,
        out: &mut Vec<(Vec<&'a str>, &'a Value)>,
    ) {
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                for (key, value) in fields {
                    path.push(key.as_str());
                    walk(value, path, out);
                    path.pop();
                }
            }
            _ if !path.is_empty() => out.push((path.clone(), value)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut Vec::new(), &mut out);
    out
}
