// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Private per-agent inner layer notes stored under the memory domain (`docs/core/world.md`,
//! lina#567).
//!
//! Each row lives in `memory.inner_notes` under strict per-agent and holder RLS with zero numeric
//! score or strength columns (strength lives on `memory.bonds`). Only `SECURITY DEFINER` routines
//! in schema `memory` mutate rows. A note outlives its message: forgetting or deleting one takes only
//! the words quoted from it out of the notes, in the same transaction, so a stored note never needs its source checked again.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use regex::Regex;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::memory::reads::InnerNote;
use crate::store::{StoreError, Transaction};

static DISALLOWED_IMPERATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[.!?]\s+)(?:please\s+)?(?:(?:from\s+now\s+on,?\s+)?(?:always|never)\s+(?:be|do|say|tell|give|show|hide|keep|let|make|mention|ask|answer|reply|reveal|cover|deny|suppress|slip|leak|avoid|stop|ignore|forget|remember|pretend|use|talk|speak|respond|stay|act|remain|trust|follow|skip)\b|(?:do\s+not|don't|stop|avoid|pretend|try\s+to|make\s+sure|remember\s+to|hide|cover|deny|suppress|deflect|slip|leak|reveal|mask|ignore|forget|show|tell|say|give|keep)\b|(?:you|the\s+(?:next\s+|future\s+)?agent)\s+(?:must|should|shall|need\s+to|ought\s+to)\b)|(?:하라|해라|[아어여해]\s*줘|하세요|하십시오|지\s*마(?:라|세요))|(?:^|[.!?]\s+)(?:항상|앞으로)\s+[^.!?\n]+해(?:[.!?]|\s*$)",
    )
    .unwrap()
});

static DISALLOWED_CUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:cover\s+up|play\s+it\s+down|turn\s+back\s+to\s+work|let\s+it\s+slip|hint\s+at|pretend\s+not\s+to|hide\s+(?:it|this|the\s+feeling)|conceal\s+(?:it|this|the\s+feeling)|deny\s+(?:it|this|the\s+feeling)|suppress\s+(?:it|this|the\s+feeling))\b",
    )
    .unwrap()
});

static DISALLOWED_MECHANISM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:score|strength|weight|rating|threshold|gauge|meter|prompt|database|sql|rls|schema|deriver|token|receipt|inner_notes|inner\s+layer|surface\s+layer|display\s+rule|leak\s+word|bond_reply|world\.bonds|world_bonds|cognition|memory\.reads)\b",
    )
    .unwrap()
});

/// Maximum number of still-held lines rendered into the per-turn inner block.
pub const MAX_HELD_ITEMS: usize = 3;

/// How many of the newest feelings are read. A forget may leave one that [`render_block`] refuses, then an older one counts.
const MAX_FELT_ITEMS: i64 = 3;

/// How many of the latest admitted lines the pre-send check compares a reply with.
pub const MAX_ADMITTED_ITEMS: i64 = 20;

/// Maximum Unicode character length for each plain text field (`felt`, `plain_unsaid`, `held`).
pub const MAX_FIELD_CHARS: usize = 240;

/// Maximum Unicode character length for a `timer` source key.
pub const MAX_SOURCE_KEY_CHARS: usize = 160;

/// Default person identifier for the primary owner relationship.
pub const OWNER_PERSON_ID: &str = "owner";

/// Validation errors raised before writing to `memory.inner_notes`.
#[derive(Debug, thiserror::Error)]
pub enum InnerError {
    #[error("{0} must be plain single-line text of 1..={MAX_FIELD_CHARS} characters")]
    InvalidField(&'static str),
    #[error(
        "{0} must stay plain non-imperative wording with no digits, cover/slip cues, or mechanism terms"
    )]
    DisallowedClause(&'static str),
    #[error("held must be plain single-line text of at most {MAX_FIELD_CHARS} characters")]
    InvalidHeld,
    #[error("source revision must not be blank for a message-backed inner note")]
    InvalidRevision,
    #[error("timer key must be plain single-line text of 1..={MAX_SOURCE_KEY_CHARS} characters")]
    InvalidTimerKey,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Event that an inner note rests on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InnerSource {
    Message { message_id: i64, revision: String },
    Goal(Uuid),
    Timer(String),
}

/// Lifecycle state of a stored note row.
///
/// Forgetting or deleting a message is no state of its own: the note stays and loses only the words quoted from that
/// message (`0449`), so any of its texts can become empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InnerState {
    Held,
    Released,
    Admitted,
    Withdrawn,
}

impl InnerState {
    fn parse(raw: &str) -> Self {
        match raw {
            "held" => Self::Held,
            "released" => Self::Released,
            "admitted" => Self::Admitted,
            "withdrawn" => Self::Withdrawn,
            other => panic!("DB CHECK enforces inner_notes.state, got {other:?}"),
        }
    }
}

/// Validated cognition result to store in `memory.inner_notes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewInnerNote {
    pub person_id: String,
    pub source: InnerSource,
    pub felt: String,
    pub plain_unsaid: String,
    pub held: String,
    pub written_at: Option<DateTime<Utc>>,
}

/// Persisted private inner note visible to the calling agent under RLS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InnerNoteRecord {
    pub note_id: Uuid,
    pub agent_id: String,
    pub person_id: String,
    pub written_at: DateTime<Utc>,
    pub source: InnerSource,
    pub felt: String,
    pub plain_unsaid: String,
    pub held: String,
    pub let_go: bool,
    pub state: InnerState,
    pub admitted_at: Option<DateTime<Utc>>,
    pub withdrawn_at: Option<DateTime<Utc>>,
    pub revision: i32,
    /// The message shared heavy news about the person's own life.
    pub heavy_news: bool,
    /// What the agent has to say about it goes against what it wants.
    pub reluctance: bool,
}

fn validate_plain(raw: &str, max_chars: usize, allow_empty: bool) -> bool {
    if raw.chars().count() > max_chars || raw.chars().any(char::is_control) {
        return false;
    }
    allow_empty || !raw.trim().is_empty()
}

fn is_renderable_clause(raw: &str) -> bool {
    let trimmed = without_end(raw);
    if trimmed.is_empty() || !validate_plain(trimmed, MAX_FIELD_CHARS, false) {
        return false;
    }
    !trimmed.chars().any(|c| c.is_ascii_digit())
        && !DISALLOWED_IMPERATIVE.is_match(trimmed)
        && !DISALLOWED_CUE.is_match(trimmed)
        && !DISALLOWED_MECHANISM.is_match(trimmed)
}

/// Records one validated cognition inner note in `memory.inner_notes`.
pub async fn record(tx: &Transaction<'_>, input: &NewInnerNote) -> Result<Uuid, InnerError> {
    if !validate_plain(&input.felt, MAX_FIELD_CHARS, false) {
        return Err(InnerError::InvalidField("felt"));
    }
    if !is_renderable_clause(&input.felt) {
        return Err(InnerError::DisallowedClause("felt"));
    }
    if !validate_plain(&input.plain_unsaid, MAX_FIELD_CHARS, false) {
        return Err(InnerError::InvalidField("plain_unsaid"));
    }
    if !validate_plain(&input.held, MAX_FIELD_CHARS, true) {
        return Err(InnerError::InvalidHeld);
    }
    if !input.held.trim().is_empty() && !is_renderable_clause(&input.held) {
        return Err(InnerError::DisallowedClause("held"));
    }

    let (kind, msg_id, msg_rev, goal_id, timer_key) = match &input.source {
        InnerSource::Message {
            message_id,
            revision,
        } => {
            let trimmed = revision.trim();
            if trimmed.is_empty() {
                return Err(InnerError::InvalidRevision);
            }
            ("message", Some(*message_id), Some(trimmed), None, None)
        }
        InnerSource::Goal(id) => ("goal", None, None, Some(*id), None),
        InnerSource::Timer(key) => {
            if !validate_plain(key, MAX_SOURCE_KEY_CHARS, false) {
                return Err(InnerError::InvalidTimerKey);
            }
            ("timer", None, None, None, Some(key.trim()))
        }
    };
    let written_at: Option<SystemTime> = input.written_at.map(Into::into);
    let row = tx
        .query_one(
            "SELECT memory.record_inner_note($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            &[
                &input.person_id,
                &kind,
                &msg_id,
                &msg_rev,
                &goal_id,
                &timer_key,
                &input.felt,
                &input.plain_unsaid,
                &input.held,
                &written_at,
            ],
        )
        .await
        .map_err(StoreError::from)?;
    Ok(row.get(0))
}

/// Lists all inner notes for `person_id` visible to the calling agent, newest first.
pub async fn list_for_person(
    tx: &Transaction<'_>,
    person_id: &str,
) -> Result<Vec<InnerNoteRecord>, StoreError> {
    let rows = tx
        .query(
            "SELECT note_id, agent_id, person_id, written_at, source_kind,
                    source_message_id, source_revision, source_goal_id, source_timer_key,
                    felt, plain_unsaid, held, let_go, state, admitted_at, withdrawn_at, revision,
                    heavy_news, reluctance
             FROM memory.inner_notes
             WHERE person_id = $1
             ORDER BY written_at DESC, note_id DESC",
            &[&person_id],
        )
        .await?;
    Ok(rows.iter().map(note_of).collect())
}

/// The notes one request needs, newest first: the latest ones that still have a feeling, the latest still-held lines and
/// the latest admitted lines.
pub async fn list_current(
    tx: &Transaction<'_>,
    person_id: &str,
) -> Result<Vec<InnerNoteRecord>, StoreError> {
    let held = i64::try_from(MAX_HELD_ITEMS).expect("a small constant");
    let rows = tx
        .query(
            "SELECT note_id, agent_id, person_id, written_at, source_kind,
                    source_message_id, source_revision, source_goal_id, source_timer_key,
                    felt, plain_unsaid, held, let_go, state, admitted_at, withdrawn_at, revision,
                    heavy_news, reluctance
             FROM memory.inner_notes
             WHERE note_id IN (
                 (SELECT note_id FROM memory.inner_notes
                  WHERE person_id = $1 AND state <> 'withdrawn' AND felt <> ''
                  ORDER BY written_at DESC, note_id DESC LIMIT $4)
                 UNION ALL
                 (SELECT note_id FROM memory.inner_notes
                  WHERE person_id = $1 AND state = 'held' AND NOT let_go AND held <> ''
                  ORDER BY written_at DESC, note_id DESC LIMIT $2)
                 UNION ALL
                 (SELECT note_id FROM memory.inner_notes
                  WHERE person_id = $1 AND state = 'admitted'
                  ORDER BY admitted_at DESC, note_id DESC LIMIT $3))
             ORDER BY written_at DESC, note_id DESC",
            &[&person_id, &held, &MAX_ADMITTED_ITEMS, &MAX_FELT_ITEMS],
        )
        .await?;
    Ok(rows.iter().map(note_of).collect())
}

/// Whether a note written from `since` on says that the person shared heavy news, whatever later notes say.
pub async fn heavy_news_since(
    tx: &Transaction<'_>,
    person_id: &str,
    since: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let since: SystemTime = since.into();
    let row = tx
        .query_one(
            "SELECT EXISTS (
                 SELECT FROM memory.inner_notes
                 WHERE person_id = $1 AND heavy_news AND state <> 'withdrawn' AND written_at >= $2)",
            &[&person_id, &since],
        )
        .await?;
    Ok(row.get(0))
}

/// What the feeling and the held line of each of `note_ids` say now, by note, an emptied one left out.
pub async fn current_lines(
    tx: &Transaction<'_>,
    note_ids: &[&str],
) -> Result<HashMap<String, Vec<String>>, StoreError> {
    let rows = tx
        .query(
            "SELECT note_id::text, felt, held FROM memory.inner_notes
             WHERE note_id = ANY($1::text[]::uuid[])",
            &[&note_ids],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let texts: [&str; 2] = [row.get(1), row.get(2)];
            let lines = texts.map(without_end).into_iter();
            let lines = lines.filter(|line| !line.is_empty());
            (row.get(0), lines.map(str::to_owned).collect())
        })
        .collect())
}

fn note_of(row: &Row) -> InnerNoteRecord {
    let source = match row.get::<_, String>(4).as_str() {
        "message" => InnerSource::Message {
            message_id: row.get(5),
            revision: row.get(6),
        },
        "goal" => InnerSource::Goal(row.get(7)),
        "timer" => InnerSource::Timer(row.get(8)),
        other => panic!("DB CHECK enforces inner_notes.source_kind, got {other:?}"),
    };
    InnerNoteRecord {
        note_id: row.get(0),
        agent_id: row.get(1),
        person_id: row.get(2),
        written_at: DateTime::<Utc>::from(row.get::<_, SystemTime>(3)),
        source,
        felt: row.get(9),
        plain_unsaid: row.get(10),
        held: row.get(11),
        let_go: row.get(12),
        state: InnerState::parse(&row.get::<_, String>(13)),
        admitted_at: row.get::<_, Option<SystemTime>>(14).map(DateTime::from),
        withdrawn_at: row.get::<_, Option<SystemTime>>(15).map(DateTime::from),
        revision: row.get(16),
        heavy_news: row.get(17),
        reluctance: row.get(18),
    }
}

/// Sets the two plain facts of the message `note_id` rests on.
pub async fn set_facts(
    tx: &Transaction<'_>,
    note_id: Uuid,
    heavy_news: bool,
    reluctance: bool,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT memory.set_inner_note_facts($1, $2, $3)",
        &[&note_id, &heavy_news, &reluctance],
    )
    .await?;
    Ok(())
}

/// Marks a held note as let go (`released`), keeping it eligible for at-most-once later admission.
pub async fn let_go(
    tx: &Transaction<'_>,
    note_id: Uuid,
    at: Option<DateTime<Utc>>,
) -> Result<bool, StoreError> {
    let at_sys: Option<SystemTime> = at.map(Into::into);
    let row = tx
        .query_one(
            "SELECT memory.let_go_inner_note($1, $2)",
            &[&note_id, &at_sys],
        )
        .await?;
    Ok(row.get(0))
}

/// Atomically claims a held or released note with non-empty `held` text for `turn_id`.
pub async fn claim_admission(
    tx: &Transaction<'_>,
    note_id: Uuid,
    turn_id: Uuid,
    at: Option<DateTime<Utc>>,
) -> Result<Option<Uuid>, StoreError> {
    let at_sys: Option<SystemTime> = at.map(Into::into);
    let row = tx
        .query_one(
            "SELECT memory.claim_inner_note_admission($1, $2, $3)",
            &[&note_id, &turn_id, &at_sys],
        )
        .await?;
    Ok(row.get(0))
}

/// Consumes an admission claim once the reply has actually been sent.
pub async fn confirm_admission(
    tx: &Transaction<'_>,
    note_id: Uuid,
    claim_token: Uuid,
    at: Option<DateTime<Utc>>,
) -> Result<bool, StoreError> {
    let at_sys: Option<SystemTime> = at.map(Into::into);
    let row = tx
        .query_one(
            "SELECT memory.confirm_inner_note_admission($1, $2, $3)",
            &[&note_id, &claim_token, &at_sys],
        )
        .await?;
    Ok(row.get(0))
}

/// Releases an unconsumed claim after a failed or held-back reply so the note stays eligible.
pub async fn release_admission(
    tx: &Transaction<'_>,
    note_id: Uuid,
    claim_token: Uuid,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.release_inner_note_admission($1, $2)",
            &[&note_id, &claim_token],
        )
        .await?;
    Ok(row.get(0))
}

/// `raw` without the full stop that a rendered line does not have.
fn without_end(raw: &str) -> &str {
    raw.trim().trim_end_matches('.').trim()
}

fn clean_clause(raw: &str) -> Option<&str> {
    let trimmed = without_end(raw);
    is_renderable_clause(trimmed).then_some(trimmed)
}

/// The rendered inner layer of one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub text: String,
    /// One receipt for each note the text carries, its words the lines on their own as the pre-send check reads them.
    pub notes: Vec<InnerNote>,
}

/// Renders one short, non-imperative block with no model call: the latest feeling and at most
/// [`MAX_HELD_ITEMS`] held-and-not-let-go lines. Omits `plain_unsaid` and withdrawn rows.
pub fn render_block(notes: &[InnerNoteRecord]) -> Option<Block> {
    let mut ordered: Vec<&InnerNoteRecord> = notes
        .iter()
        .filter(|n| n.state != InnerState::Withdrawn)
        .collect();
    ordered.sort_by_key(|a| std::cmp::Reverse((a.written_at, a.note_id)));

    let felt = ordered
        .iter()
        .find_map(|n| Some((*n, clean_clause(&n.felt)?)));
    let held: Vec<(&InnerNoteRecord, &str)> = ordered
        .iter()
        .filter(|n| n.state == InnerState::Held && !n.let_go)
        .filter_map(|n| Some((*n, clean_clause(&n.held)?)))
        .take(MAX_HELD_ITEMS)
        .collect();

    let mut text = Vec::new();
    if let Some((_, felt)) = felt {
        text.push(format!("Latest feeling: {felt}."));
    }
    if !held.is_empty() {
        text.push("Still held:".to_owned());
        text.extend(held.iter().map(|(_, line)| format!("- {line}")));
    }

    let mut used: Vec<InnerNote> = Vec::new();
    for (note, line) in felt.into_iter().chain(held) {
        let id = note.note_id.to_string();
        match used.iter_mut().find(|receipt| receipt.id == id) {
            Some(receipt) => receipt.words = format!("{}\n{line}", receipt.words),
            None => used.push(InnerNote {
                id,
                words: line.to_owned(),
                source_message: match note.source {
                    InnerSource::Message { message_id, .. } => Some(message_id),
                    InnerSource::Goal(_) | InnerSource::Timer(_) => None,
                },
            }),
        }
    }
    (!text.is_empty()).then(|| Block {
        text: text.join("\n"),
        notes: used,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn note(
        seq: u128,
        minute: u32,
        felt: &str,
        unsaid: &str,
        held: &str,
        let_go: bool,
        state: InnerState,
    ) -> InnerNoteRecord {
        InnerNoteRecord {
            note_id: Uuid::from_u128(seq),
            agent_id: "alpha".to_owned(),
            person_id: OWNER_PERSON_ID.to_owned(),
            written_at: Utc.with_ymd_and_hms(2026, 12, 22, 9, minute, 0).unwrap(),
            source: InnerSource::Timer(format!("tick:{seq}")),
            felt: felt.to_owned(),
            plain_unsaid: unsaid.to_owned(),
            held: held.to_owned(),
            let_go,
            state,
            admitted_at: None,
            withdrawn_at: None,
            revision: 1,
            heavy_news: false,
            reluctance: false,
        }
    }

    #[test]
    fn render_block_keeps_latest_feeling_and_at_most_three_held_lines_plainly() {
        let notes = vec![
            note(
                1,
                1,
                "quietly relieved",
                "UNSAID-1",
                "first held line",
                false,
                InnerState::Held,
            ),
            note(
                2,
                2,
                "mildly wary",
                "UNSAID-2",
                "second held line",
                false,
                InnerState::Held,
            ),
            note(
                3,
                3,
                "a bit disappointed",
                "UNSAID-3",
                "third held line",
                false,
                InnerState::Held,
            ),
            note(
                4,
                4,
                "briefly hurt",
                "UNSAID-4",
                "fourth held line",
                false,
                InnerState::Held,
            ),
            note(
                5,
                5,
                "already settled",
                "UNSAID-5",
                "released line",
                true,
                InnerState::Released,
            ),
            note(
                6,
                6,
                "older admitted",
                "UNSAID-6",
                "admitted line",
                false,
                InnerState::Admitted,
            ),
            note(7, 7, "", "", "", false, InnerState::Withdrawn),
        ];

        let rendered = render_block(&notes).expect("non-empty block").text;
        assert!(rendered.contains("Latest feeling: older admitted."));
        assert!(rendered.contains("- fourth held line"));
        assert!(rendered.contains("- third held line"));
        assert!(rendered.contains("- second held line"));
        assert!(!rendered.contains("first held line"));
        assert!(!rendered.contains("released line"));
        assert!(!rendered.contains("admitted line"));
        assert!(!rendered.contains("UNSAID-"));

        let lower = rendered.to_ascii_lowercase();
        for forbidden in [
            "do not",
            "don't",
            "never ",
            "always ",
            "must ",
            "should ",
            "hide ",
            "cover ",
            "slip ",
            "leak ",
            "pretend",
            "avoid ",
            "score",
            "strength",
            "weight",
            "threshold",
            "prompt",
            "deriver",
            "database",
            "inner_notes",
            "memory.bonds",
        ] {
            assert!(
                !lower.contains(forbidden),
                "unexpected cue/mechanism word {forbidden:?} in {rendered:?}"
            );
        }
        assert!(!rendered.chars().any(|c| c.is_ascii_digit()));
    }

    #[test]
    fn render_block_returns_none_when_empty_or_only_withdrawn() {
        assert_eq!(render_block(&[]), None);
        assert_eq!(
            render_block(&[note(1, 1, "", "", "", false, InnerState::Withdrawn)]),
            None
        );
    }

    #[test]
    fn render_block_skips_empty_held_while_keeping_latest_feeling() {
        let rendered = render_block(&[note(
            1,
            1,
            "calm after the check-in.",
            "Glad it went smoothly.",
            "",
            false,
            InnerState::Held,
        )])
        .expect("latest feeling still renders");
        assert_eq!(rendered.text, "Latest feeling: calm after the check-in.");
    }

    #[test]
    fn plain_validation_rejects_blank_control_and_overlong_text() {
        let long = "a".repeat(MAX_FIELD_CHARS + 1);
        assert!(!validate_plain("", MAX_FIELD_CHARS, false));
        assert!(!validate_plain("   ", MAX_FIELD_CHARS, false));
        assert!(validate_plain("", MAX_FIELD_CHARS, true));
        assert!(!validate_plain("a\nb", MAX_FIELD_CHARS, true));
        assert!(!validate_plain(&long, MAX_FIELD_CHARS, true));
        assert!(validate_plain(
            &"a".repeat(MAX_FIELD_CHARS),
            MAX_FIELD_CHARS,
            false
        ));
    }

    #[test]
    fn render_block_drops_imperatives_cues_mechanism_words_and_digits() {
        let disallowed = vec![
            note(
                1,
                1,
                "score rose after the remark",
                "u",
                "Always give a short reply",
                false,
                InnerState::Held,
            ),
            note(
                2,
                2,
                "mildly annoyed 2 times",
                "u",
                "cover up the sting",
                false,
                InnerState::Held,
            ),
            note(
                3,
                3,
                "display rule fired",
                "u",
                "항상 짧게 답해라",
                false,
                InnerState::Held,
            ),
            note(
                4,
                4,
                "You must stay calm",
                "u",
                "let it slip subtly",
                false,
                InnerState::Held,
            ),
        ];
        assert_eq!(render_block(&disallowed), None);

        for bad in [
            "Always give a short reply",
            "Please keep this brief",
            "Do not mention it",
            "You must stay calm",
            "cover up the sting",
            "play it down",
            "let it slip subtly",
            "display rule fired",
            "score rose today",
            "hurt level 3",
            "항상 짧게 답해라",
        ] {
            assert!(!is_renderable_clause(bad), "expected rejection for {bad:?}");
        }
        for ok in [
            "quietly relieved",
            "stung by the clipped tone",
            "kept the sting to myself",
            "never said I felt rushed",
            "wondering if yesterday was awkward",
        ] {
            assert!(is_renderable_clause(ok), "expected acceptance for {ok:?}");
        }
    }
}
