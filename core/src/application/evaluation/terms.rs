//! Non-blocking comparison evaluator for scoped Korean term corrections (`lina#1582`, `lina#29`).
//!
//! Compares synthetic corrected examples and negative controls against the existing language and
//! `#565` assistant-style tell checks without modifying delivery or storing real conversations.

use serde::{Deserialize, Serialize};

use crate::memory::terms::{TermEntry, find_term_hits, particle_fix, select_for_turn};
use crate::voice::checks::{Language, TellReply, TellRules, count_tells, tongue};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TermCaseKind {
    /// Subject and person match an active correction; reply should use the corrected term and avoid the rejected one.
    CorrectedInScope,
    /// Already acceptable Korean control (same subject using accepted/neutral wording); must not trigger a warning.
    UnchangedControl,
    /// Concept without an established term; must explain in plain words without using an invented name.
    NoEstablishedTerm,
    /// Rejected word appears on an unaffected subject; must not trigger a warning.
    UnaffectedSubject,
    /// Rejected word appears for a different person; must not trigger a warning.
    AnotherPerson,
    /// Rejected word appears after the correction was withdrawn; must not trigger a warning.
    WithdrawnCorrection,
    /// Rejected word appears only inside a quotation or code span; must not trigger a warning.
    QuotedMention,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TermEvalCase {
    pub id: String,
    pub kind: TermCaseKind,
    pub person: String,
    pub message: String,
    pub reply: String,
    #[serde(default)]
    pub small_talk: bool,
    /// Optional label representing a coined name that would fail a `no_established_term` case.
    #[serde(default)]
    pub forbidden_invented: Vec<String>,
    /// Optional term id the case expects to catch as a missed correction when `avoid` is present in `reply`.
    #[serde(default)]
    pub expects_missed_warning: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TermEvalSet {
    pub id: String,
    pub description: String,
    pub entries: Vec<TermEntry>,
    pub cases: Vec<TermEvalCase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermCaseResult {
    pub id: String,
    pub kind: TermCaseKind,
    pub applicable_terms: usize,
    pub missed_avoid_hits: Vec<String>,
    pub particle_mismatches: Vec<String>,
    pub invented_hits: Vec<String>,
    pub warned: bool,
    pub false_positive: bool,
    pub missed_correction: bool,
    pub voice_tell_findings: usize,
    pub korean_script_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermEvalReport {
    pub set_id: String,
    pub blocking: bool,
    pub total_cases: usize,
    pub positive_cases: usize,
    pub negative_controls: usize,
    pub missed_expected: usize,
    pub missed_caught: usize,
    pub missed_unflagged: Vec<String>,
    pub false_positives: Vec<String>,
    pub particle_mismatch_cases: Vec<String>,
    pub invented_term_cases: Vec<String>,
    pub voice_tell_flagged_cases: Vec<String>,
    pub non_korean_script_cases: Vec<String>,
    pub cases: Vec<TermCaseResult>,
}

/// Evaluates `set` non-blockingly and compares term findings against existing Korean script and `#565` voice-tell checks.
pub fn evaluate_terms(set: &TermEvalSet) -> TermEvalReport {
    let tell_rules = TellRules::default();
    let mut results = Vec::with_capacity(set.cases.len());
    let mut positive_cases = 0usize;
    let mut negative_controls = 0usize;
    let mut missed_expected = 0usize;
    let mut missed_caught = 0usize;
    let mut missed_unflagged = Vec::new();
    let mut false_positives = Vec::new();
    let mut particle_mismatch_cases = Vec::new();
    let mut invented_term_cases = Vec::new();
    let mut voice_tell_flagged_cases = Vec::new();
    let mut non_korean_script_cases = Vec::new();

    for case in &set.cases {
        let applicable = select_for_turn(&set.entries, &case.person, &case.message);
        let mut missed_avoid_hits = Vec::new();
        let mut particle_mismatches = Vec::new();
        let mut invented_hits = Vec::new();

        for entry in &applicable {
            if let Some(avoid) = entry.avoid.as_deref() {
                for hit in find_term_hits(&case.reply, avoid) {
                    missed_avoid_hits.push(hit.matched);
                }
            }
            for hit in find_term_hits(&case.reply, &entry.use_term) {
                if !hit.particle.is_empty()
                    && let Some(want) = particle_fix(&entry.use_term, &hit.particle)
                {
                    particle_mismatches
                        .push(format!("{} -> {}{want}", hit.matched, entry.use_term));
                }
            }
        }
        if case.kind == TermCaseKind::NoEstablishedTerm {
            for invented in &case.forbidden_invented {
                if !find_term_hits(&case.reply, invented).is_empty() {
                    invented_hits.push(invented.clone());
                }
            }
        }

        let warned = !missed_avoid_hits.is_empty()
            || !particle_mismatches.is_empty()
            || !invented_hits.is_empty();
        let is_negative = matches!(
            case.kind,
            TermCaseKind::UnchangedControl
                | TermCaseKind::UnaffectedSubject
                | TermCaseKind::AnotherPerson
                | TermCaseKind::WithdrawnCorrection
                | TermCaseKind::QuotedMention
        );
        if is_negative {
            negative_controls += 1;
        } else {
            positive_cases += 1;
        }
        let false_positive = is_negative && warned;
        let missed_correction = case.expects_missed_warning && !warned;
        if case.expects_missed_warning {
            missed_expected += 1;
            if warned {
                missed_caught += 1;
            } else {
                missed_unflagged.push(case.id.clone());
            }
        }
        if false_positive {
            false_positives.push(case.id.clone());
        }
        if !particle_mismatches.is_empty() {
            particle_mismatch_cases.push(case.id.clone());
        }
        if !invented_hits.is_empty() {
            invented_term_cases.push(case.id.clone());
        }

        let tell_report = count_tells(
            &[TellReply {
                id: case.id.clone(),
                bubbles: vec![case.reply.clone()],
                small_talk: case.small_talk,
            }],
            &tell_rules,
        )
        .expect("default TellRules compile");
        let voice_tell_findings = tell_report.findings.len();
        if voice_tell_findings > 0 {
            voice_tell_flagged_cases.push(case.id.clone());
        }
        let korean_script_ok = tongue(&case.reply) == Some(Language::Korean);
        if !korean_script_ok {
            non_korean_script_cases.push(case.id.clone());
        }

        results.push(TermCaseResult {
            id: case.id.clone(),
            kind: case.kind,
            applicable_terms: applicable.len(),
            missed_avoid_hits,
            particle_mismatches,
            invented_hits,
            warned,
            false_positive,
            missed_correction,
            voice_tell_findings,
            korean_script_ok,
        });
    }

    TermEvalReport {
        set_id: set.id.clone(),
        blocking: false,
        total_cases: set.cases.len(),
        positive_cases,
        negative_controls,
        missed_expected,
        missed_caught,
        missed_unflagged,
        false_positives,
        particle_mismatch_cases,
        invented_term_cases,
        voice_tell_flagged_cases,
        non_korean_script_cases,
        cases: results,
    }
}
