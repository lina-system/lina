//! One writer for each kind of source. Each masks every text field before anything reaches the store, and the store
//! names, grades and hashes the original.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::coverage::{self, Recorded, Report, rfc3339};
use super::sources::{Kind, Source};
use super::{CaptureError, invalid, time};
use crate::permissions::redact;
use crate::store::Transaction;

/// One thing a source observed, as the device names it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub native_event_id: String,
    /// The source's own name for this version. Without one, the content names it.
    pub revision: Option<String>,
    pub text: String,
    /// What else describes it, such as the app, the window title or the site.
    #[serde(default)]
    pub fields: Map<String, Value>,
    pub observed_at: String,
    /// The end of an observation that covers a span.
    pub observed_until: Option<String>,
}

/// An observation that may be kept. Only [`mask`] makes one, so no writer can keep unmasked text.
struct Masked {
    native_event_id: String,
    revision: Option<String>,
    text: String,
    fields: Value,
    observed_at: DateTime<Utc>,
    observed_until: Option<DateTime<Utc>>,
}

fn mask(item: &Observation, now: DateTime<Utc>) -> Result<Masked, CaptureError> {
    for (name, value) in [
        ("native_event_id", Some(&item.native_event_id)),
        ("revision", item.revision.as_ref()),
    ] {
        let Some(value) = value else { continue };
        if value.trim().is_empty() || value.len() > 512 {
            return Err(invalid(format!("{name} must have 1 to 512 bytes")));
        }
        // Two masked names could become one, so a name with a secret in it is refused instead. A name of digits alone is
        // a counter, and one in ten of the longer ones passes for a card number.
        let counter = value.bytes().all(|b| b.is_ascii_digit());
        if !counter && redact::captured(value) != *value {
            return Err(invalid(format!("{name} must not carry a secret")));
        }
    }
    if item.text.trim().is_empty() {
        return Err(invalid("text must not be blank"));
    }
    let observed_at = time("observed_at", &item.observed_at)?;
    let observed_until = item
        .observed_until
        .as_deref()
        .map(|at| time("observed_until", at))
        .transpose()?;
    if observed_until.is_some_and(|until| until < observed_at) {
        return Err(invalid("observed_until must not be before observed_at"));
    }
    if observed_until.unwrap_or(observed_at) > now + coverage::CLOCK_SKEW {
        return Err(invalid("an observation must not be in the future"));
    }
    Ok(Masked {
        native_event_id: item.native_event_id.clone(),
        revision: item.revision.clone(),
        text: redact::captured(&item.text),
        fields: redact::captured_json(&Value::Object(item.fields.clone())),
        observed_at,
        observed_until,
    })
}

/// Whether a writer takes `item`, for a reader that leaves a refused one out instead of losing its whole pass.
pub(super) fn takes(item: &Observation, now: DateTime<Utc>) -> bool {
    mask(item, now).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Kept,
    /// This revision of the event is already kept.
    Repeated,
    /// This revision is kept with other content, which stays.
    Conflict,
    /// LINA's own screen reading covers what an outside summary describes.
    Cut,
    Off,
}

/// What names an original on every intake path (docs/core/capture.md).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reference {
    pub source_owner: &'static str,
    pub source_instance: String,
    pub native_event_id: String,
    pub revision: String,
    pub observed_at: String,
    pub received_at: String,
    pub holder: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Original {
    /// The store's id, by which later steps cite and open it.
    pub id: i64,
    pub reference: Reference,
    pub grade: String,
    pub payload_sha256: String,
}

/// What became of one observation, with the original it is kept as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Kept {
    pub native_event_id: String,
    pub outcome: Outcome,
    pub original: Option<Original>,
}

fn of_kind(source: &Source, kind: Kind) -> Result<(), CaptureError> {
    if source.kind == kind {
        return Ok(());
    }
    Err(invalid(format!(
        "the source {} is a {} source",
        source.instance,
        source.kind.as_str()
    )))
}

/// Keeps one item handed over on purpose.
pub async fn submission(
    tx: &Transaction<'_>,
    source: &Source,
    item: &Observation,
    now: DateTime<Utc>,
) -> Result<Kept, CaptureError> {
    of_kind(source, Kind::Submission)?;
    keep(tx, source, mask(item, now)?, now).await
}

/// Keeps what one pass of a periodic reader found, with the interval the pass covers. A pass that found nothing or
/// failed is recorded too.
pub async fn periodic(
    tx: &Transaction<'_>,
    source: &Source,
    items: &[Observation],
    pass: &Report,
    now: DateTime<Utc>,
) -> Result<(Vec<Kept>, Recorded), CaptureError> {
    of_kind(source, Kind::Periodic)?;
    let mut pass = coverage::check(source, pass, now)?;
    let kept = keep_all(tx, source, items, now).await?;
    pass.refused = kept.iter().filter(|k| k.outcome == Outcome::Off).count();
    Ok((kept, coverage::record(tx, source, &pass).await?))
}

/// Keeps what a stream observed since its last call. Its coverage comes on its own beat ([`coverage::record`]), so a
/// quiet stream still says it is alive.
pub async fn stream(
    tx: &Transaction<'_>,
    source: &Source,
    items: &[Observation],
    now: DateTime<Utc>,
) -> Result<Vec<Kept>, CaptureError> {
    of_kind(source, Kind::Stream)?;
    keep_all(tx, source, items, now).await
}

/// Masks and checks every item before it writes the first one, so a refused batch keeps nothing.
async fn keep_all(
    tx: &Transaction<'_>,
    source: &Source,
    items: &[Observation],
    now: DateTime<Utc>,
) -> Result<Vec<Kept>, CaptureError> {
    let masked: Vec<Masked> = items
        .iter()
        .map(|item| mask(item, now))
        .collect::<Result<_, _>>()?;
    let mut kept = Vec::with_capacity(masked.len());
    for item in masked {
        kept.push(keep(tx, source, item, now).await?);
    }
    Ok(kept)
}

async fn keep(
    tx: &Transaction<'_>,
    source: &Source,
    item: Masked,
    now: DateTime<Utc>,
) -> Result<Kept, CaptureError> {
    let row = tx
        .query_one(
            "SELECT outcome, (original).revision, (original).observed_at, (original).received_at,
                 (original).holder, (original).grade, (original).payload_sha256, (original).original_id
             FROM capture.keep_original($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            &[
                &source.id,
                &source.kind.as_str(),
                &item.native_event_id,
                &item.revision,
                &item.text,
                &item.fields,
                &SystemTime::from(item.observed_at),
                &item.observed_until.map(SystemTime::from),
                &SystemTime::from(now),
            ],
        )
        .await?;
    let outcome = match row.get(0) {
        "kept" => Outcome::Kept,
        "repeated" => Outcome::Repeated,
        "conflict" => Outcome::Conflict,
        "cut" => Outcome::Cut,
        "off" => Outcome::Off,
        _ => return Err(CaptureError::Missing),
    };
    let original = row.get::<_, Option<String>>(1).map(|revision| Original {
        id: row.get(7),
        reference: Reference {
            source_owner: "capture",
            source_instance: source.instance.clone(),
            native_event_id: item.native_event_id.clone(),
            revision,
            observed_at: rfc3339(row.get::<_, SystemTime>(2).into()),
            received_at: rfc3339(row.get::<_, SystemTime>(3).into()),
            holder: row.get(4),
        },
        grade: row.get(5),
        payload_sha256: row.get(6),
    });
    Ok(Kept {
        native_event_id: item.native_event_id,
        outcome,
        original,
    })
}
