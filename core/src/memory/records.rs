//! Typed records (docs/core/records.md): the types declared, the entries the person gave, and the day totals read from
//! them. The original of an entry stays in `talk`; an entry cites its message and the part that holds its photo.

use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

mod contract;

pub use contract::{Contract, Field, FieldType, RecordType, Refused};

/// The longest range one read covers, in days.
const MAX_DAYS: i64 = 366;

const DECLARE: &str = "SELECT memory.declare_record_type($1, $2)";
const IN_FORCE: &str =
    "SELECT DISTINCT ON (record_type) record_type, version, contract, declared_at
    FROM memory.record_types WHERE $1::text IS NULL OR record_type = $1
    ORDER BY record_type, version DESC";
const ADD: &str =
    "SELECT entry, replayed FROM memory.add_record($1, $2, $3, $4::text::date, $5, $6, $7)";
const CURRENT_OF_DAYS: &str = "e.record_type = $1 AND r.replaced_at IS NULL
        AND r.day BETWEEN $2::text::date AND $3::text::date
    ORDER BY r.day, r.observed_at, r.recorded_at, e.entry_id";
const REVISIONS_OF_ENTRY: &str = "e.entry_id = $1 ORDER BY r.revision DESC";
/// Sums are exact decimals made by the store. A total covers one unit: a version of the type that declared another unit
/// makes a total of its own, and an entry whose version has no such field counts as unknown.
const TOTALS: &str = "WITH held AS (
        SELECT r.entry_id, r.day, r.observed_at, r.fields, t.contract
        FROM memory.record_entries e
        JOIN memory.record_revisions r USING (entry_id)
        JOIN memory.record_types t ON t.record_type = e.record_type AND t.version = r.type_version
        WHERE e.record_type = $1 AND r.replaced_at IS NULL AND r.day BETWEEN $2::text::date AND $3::text::date
    ), declared AS (
        SELECT h.entry_id, h.day, f.field ->> 'name' AS name, f.field ->> 'unit' AS unit, f.at
        FROM held h, jsonb_array_elements(h.contract -> 'fields') WITH ORDINALITY AS f(field, at)
        WHERE (f.field ->> 'total')::boolean
    ), wanted AS (
        SELECT day, name, unit, min(at) AS at FROM declared GROUP BY day, name, unit
    ), counted AS (
        SELECT w.*, h.entry_id, h.observed_at,
            CASE WHEN d.name IS NOT NULL THEN (h.fields ->> w.name)::numeric END AS value
        FROM wanted w JOIN held h USING (day)
        LEFT JOIN declared d ON d.entry_id = h.entry_id AND d.name = w.name
        WHERE d.name IS NULL OR d.unit IS NOT DISTINCT FROM w.unit
    )
    SELECT to_char(day, 'YYYY-MM-DD'), name, unit, sum(value)::text, count(value),
        coalesce(array_agg(entry_id ORDER BY observed_at, entry_id) FILTER (WHERE value IS NULL), '{}')
    FROM counted GROUP BY day, name, unit, at ORDER BY day, at, unit";
const PHOTO: &str =
    "SELECT s.source_agent, s.message_uid, s.position, s.sha256, s.size, s.media_type
    FROM memory.record_sources s JOIN memory.record_revisions r USING (entry_id, revision)
    WHERE s.entry_id = $1 AND r.replaced_at IS NULL AND s.position IS NOT NULL
    ORDER BY s.message_id, s.position LIMIT 1";

fn revisions(which: &str) -> String {
    format!(
        "SELECT e.entry_id, e.record_type, r.type_version, r.revision, to_char(r.day, 'YYYY-MM-DD'), r.observed_at,
            r.grade, r.fields, t.contract, r.recorded_at, r.replaced_at,
            (SELECT jsonb_agg(jsonb_build_object('message', 'msg:' || s.message_uid, 'agent', s.source_agent,
                    'photo', s.position IS NOT NULL, 'sha256', s.sha256) ORDER BY s.message_id, s.position)
                FROM memory.record_sources s WHERE s.entry_id = r.entry_id AND s.revision = r.revision)
        FROM memory.record_entries e
        JOIN memory.record_revisions r USING (entry_id)
        JOIN memory.record_types t ON t.record_type = e.record_type AND t.version = r.type_version
        WHERE {which}"
    )
}

/// One version of a type, as declared.
#[derive(Debug, Serialize)]
pub struct Declared {
    pub record_type: String,
    pub version: i32,
    #[serde(flatten)]
    pub contract: Contract,
    pub declared_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Kept {
    pub name: String,
    /// Null is an unknown value.
    pub value: Value,
    pub unit: Option<String>,
}

/// One revision of an entry: the current one when nothing replaced it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    pub id: Uuid,
    pub record_type: String,
    pub version: i32,
    pub revision: i32,
    pub day: String,
    pub observed_at: String,
    pub grade: String,
    pub fields: Vec<Kept>,
    pub unknown: Vec<String>,
    pub sources: Value,
    pub recorded_at: String,
    pub replaced_at: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Detail {
    pub entry: Entry,
    pub revisions: Vec<Entry>,
}

/// What the entries of one day add up to in one unit.
#[derive(Debug, PartialEq, Serialize)]
pub struct Total {
    pub day: String,
    pub field: String,
    pub unit: Option<String>,
    /// Null when no entry of the day has a known value.
    pub value: Option<serde_json::Number>,
    /// How many entries the value adds up.
    pub entries: i64,
    /// The entries whose value is unknown, which the value leaves out.
    pub unknown: Vec<Uuid>,
}

/// An inclusive range of days.
#[derive(Clone, Copy, Debug)]
pub struct Days {
    from: NaiveDate,
    to: NaiveDate,
}

impl Days {
    pub fn new(from: NaiveDate, to: NaiveDate) -> Option<Self> {
        (0..MAX_DAYS)
            .contains(&(to - from).num_days())
            .then_some(Self { from, to })
    }
}

/// An entry to write: the values its contract accepted, and the message of the person's they come from.
pub struct Observation<'a> {
    pub of: &'a Declared,
    pub fields: Map<String, Value>,
    pub day: NaiveDate,
    pub message_id: i64,
    pub message_uid: &'a str,
    /// The part of the message's input that holds the photo, counting from 0.
    pub photo: Option<i32>,
}

impl Observation<'_> {
    /// The same values from the same message are one entry, whichever call gives them.
    fn source_key(&self) -> String {
        let said = serde_json::json!([
            self.of.record_type,
            self.fields,
            self.day.to_string(),
            self.photo
        ]);
        let digest = base16ct::lower::encode_string(&Sha256::digest(said.to_string()));
        format!("msg:{}:{digest}", self.message_uid)
    }
}

pub struct Added {
    pub id: Uuid,
    /// The entry was there already: this call wrote nothing.
    pub replayed: bool,
}

/// Where the photo of an entry is: a part of a message, and its object when that part is a large file.
pub struct Photo {
    pub agent: String,
    pub message: String,
    pub part: i32,
    pub stored: Option<Stored>,
}

pub struct Stored {
    pub sha256: String,
    pub size: i64,
    pub media_type: String,
}

/// Puts a contract in force, and gives its version: the one in force when it is the same contract.
pub async fn declare(
    tx: &Transaction<'_>,
    record_type: &RecordType,
    contract: &Contract,
) -> Result<i32, StoreError> {
    let row = tx
        .query_one(DECLARE, &[&record_type.as_str(), &Json(contract)])
        .await?;
    Ok(row.get(0))
}

/// The version in force of every type, by name.
pub async fn types(tx: &Transaction<'_>) -> Result<Vec<Declared>, StoreError> {
    in_force(tx, None).await
}

pub async fn type_named(tx: &Transaction<'_>, name: &str) -> Result<Option<Declared>, StoreError> {
    Ok(in_force(tx, Some(name)).await?.pop())
}

async fn in_force(tx: &Transaction<'_>, name: Option<&str>) -> Result<Vec<Declared>, StoreError> {
    tx.query(IN_FORCE, &[&name])
        .await?
        .iter()
        .map(|row| {
            Ok(Declared {
                record_type: row.get(0),
                version: row.get(1),
                contract: row.try_get::<_, Json<Contract>>(2)?.0,
                declared_at: instant(row.get(3)),
            })
        })
        .collect()
}

/// Writes an entry from a live message of the person's, or gives back the one the same call wrote before.
pub async fn add(tx: &Transaction<'_>, observation: &Observation<'_>) -> Result<Added, StoreError> {
    let row = tx
        .query_one(
            ADD,
            &[
                &observation.of.record_type,
                &observation.of.version,
                &Json(&observation.fields),
                &observation.day.to_string(),
                &observation.message_id,
                &observation.photo,
                &observation.source_key(),
            ],
        )
        .await?;
    Ok(Added {
        id: row.get(0),
        replayed: row.get(1),
    })
}

/// The current entries of a type over a range of days, oldest first.
pub async fn list(
    tx: &Transaction<'_>,
    record_type: &str,
    days: Days,
) -> Result<Vec<Entry>, StoreError> {
    let (from, to) = (days.from.to_string(), days.to.to_string());
    tx.query(&revisions(CURRENT_OF_DAYS), &[&record_type, &from, &to])
        .await?
        .iter()
        .map(entry)
        .collect()
}

/// The totals of each day of the range that has entries, computed from them now.
pub async fn totals(
    tx: &Transaction<'_>,
    record_type: &str,
    days: Days,
) -> Result<Vec<Total>, StoreError> {
    let (from, to) = (days.from.to_string(), days.to.to_string());
    let rows = tx.query(TOTALS, &[&record_type, &from, &to]).await?;
    Ok(rows
        .iter()
        .map(|row| Total {
            day: row.get(0),
            field: row.get(1),
            unit: row.get(2),
            value: row
                .get::<_, Option<&str>>(3)
                .and_then(|sum| sum.parse().ok()),
            entries: row.get(4),
            unknown: row.get(5),
        })
        .collect())
}

/// One entry with every revision, newest first.
pub async fn detail(tx: &Transaction<'_>, id: Uuid) -> Result<Option<Detail>, StoreError> {
    let revisions = tx
        .query(&revisions(REVISIONS_OF_ENTRY), &[&id])
        .await?
        .iter()
        .map(entry)
        .collect::<Result<Vec<_>, StoreError>>()?;
    let current = revisions.iter().find(|r| r.replaced_at.is_none()).cloned();
    Ok(current.map(|entry| Detail { entry, revisions }))
}

pub async fn photo(tx: &Transaction<'_>, id: Uuid) -> Result<Option<Photo>, StoreError> {
    Ok(tx.query_opt(PHOTO, &[&id]).await?.map(|row| Photo {
        agent: row.get(0),
        message: row.get(1),
        part: row.get(2),
        stored: row.get::<_, Option<String>>(3).map(|sha256| Stored {
            sha256,
            size: row.get(4),
            media_type: row.get(5),
        }),
    }))
}

fn instant(at: SystemTime) -> String {
    DateTime::<Utc>::from(at).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn entry(row: &Row) -> Result<Entry, StoreError> {
    let values = row.try_get::<_, Json<Map<String, Value>>>(7)?.0;
    let contract = row.try_get::<_, Json<Contract>>(8)?.0;
    let fields: Vec<Kept> = contract
        .fields()
        .iter()
        .filter_map(|field| {
            Some(Kept {
                name: field.name.clone(),
                value: values.get(&field.name)?.clone(),
                unit: field.unit.clone(),
            })
        })
        .collect();
    Ok(Entry {
        id: row.get(0),
        record_type: row.get(1),
        version: row.get(2),
        revision: row.get(3),
        day: row.get(4),
        observed_at: instant(row.get(5)),
        grade: row.get(6),
        unknown: fields
            .iter()
            .filter(|kept| kept.value.is_null())
            .map(|kept| kept.name.clone())
            .collect(),
        fields,
        sources: row.get(11),
        recorded_at: instant(row.get(9)),
        replaced_at: row.get::<_, Option<SystemTime>>(10).map(instant),
    })
}
