//! Synthetic and private labelled-set evaluator for natural Korean replies (`lina#29`).
//!
//! Scores deterministic language checks (scoped word list, particle batchim agreement, small
//! calque catalog, translationese patterns, invented terms) alongside `#565` assistant-style
//! tells without modifying reply delivery. Private sets use [`KoreanRatesReport`], which
//! structurally carries only aggregate counts and rates and never raw text, IDs, or spans.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::memory::terms::{
    TermEntry, find_term_hits, is_hangul, mask_quotes_and_code, particle_fix, select_for_turn,
};
use crate::voice::checks::{Language, TellReply, TellRules, count_tells, tongue};

const CHECK_ORDER: [&str; 7] = [
    "word_list",
    "particle",
    "calque",
    "translationese",
    "invented_term",
    "any_korean",
    "voice_tell",
];

const GENERAL_PARTICLE_SUFFIXES: &[(&str, usize)] = &[("으로", 2), ("을", 2), ("를", 1), ("은", 2)];

/// Small unscoped English-to-Korean noun/verb calque catalog used for baseline measurement.
const CALQUE_TERMS: &[&str] = &[
    "슬롯",
    "칸",
    "컨텍스트",
    "블로커",
    "오너십",
    "얼라인먼트",
    "스코프",
    "스콥",
    "프라이어리티",
    "딜리버리",
    "가드레일",
    "트레이드오프",
];

static CALQUE_PHRASES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("싱크", r"싱크(?:를|가)?\s*(?:맞추|맞췄|맞춥|하|했|합)"),
        (
            "핸들링",
            r"핸들링(?:하|했|합|할|해|을|이|은|는|에|으로|$|\s|[,.!?])",
        ),
        ("핸들하다", r"핸들(?:하|했|합|할|해)"),
        (
            "얼라인",
            r"얼라인(?:하|했|합|할|한|해|을|이|은|는|에|$|\s|[,.!?])",
        ),
        (
            "팔로업",
            r"팔로업(?:하|했|합|할|한|해|을|이|은|는|에|$|\s|[,.!?])",
        ),
        (
            "리마인드",
            r"리마인드(?:하|했|합|할|한|해|를|가|는|에|$|\s|[,.!?])",
        ),
        ("액션 아이템", r"액션\s*아이템"),
        ("의미를 만들다", r"의미를\s*만(?:들|듭|든|드)"),
        ("차이를 만들다", r"차이를\s*만(?:들|듭|든|드)"),
        ("시간을 가지다", r"시간을\s*(?:가지|가졌|가집|갖|가질)"),
    ]
    .into_iter()
    .map(|(name, pat)| (name, Regex::new(pat).expect("valid calque regex")))
    .collect()
});

static TRANSLATIONESE_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        (
            "double_passive",
            r"(?:되어|보여|쓰여|불리워|나뉘어|놓여|담겨|잊혀)(?:지|진|질|집|졌|져)",
        ),
        ("have_calque", r"(?:을|를)\s*가지고\s*있"),
        ("in_regards_to", r"(?:함에|하는\s*데|에)\s*있어서"),
        ("by_passive", r"에\s*의(?:해|하여)\s"),
        ("possible_to", r"하는\s*것이\s*가능(?:합|하|했|한)"),
        ("enable_calque", r"할\s*수\s*(?:있게\s*됩|있도록\s*만듭)"),
        ("stiff_about", r"에\s*대하여"),
        ("nominal_need", r"의\s*필요성이\s*있"),
        (
            "pronoun_you",
            r"(?:^|[\s,.!?])(?:당신은|당신의|당신에게|당신을)(?:$|[\s,.!?])",
        ),
        (
            "dummy_subject",
            r"(?:^|[.!?]\s+)(?:그것은|그것이|이것은|이것이)\s",
        ),
    ]
    .into_iter()
    .map(|(name, pat)| (name, Regex::new(pat).expect("valid translationese regex")))
    .collect()
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    WordList,
    Particle,
    Calque,
    Translationese,
    InventedTerm,
    VoiceTell,
}

impl IssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WordList => "word_list",
            Self::Particle => "particle",
            Self::Calque => "calque",
            Self::Translationese => "translationese",
            Self::InventedTerm => "invented_term",
            Self::VoiceTell => "voice_tell",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KoreanLabel {
    /// A person corrected this reply; `correction` carries the accepted wording.
    Corrected,
    /// A person explicitly marked this reply as having nothing to fix.
    Clean,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KoreanEvalCase {
    pub id: String,
    pub label: KoreanLabel,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<IssueKind>,
    pub person: String,
    pub message: String,
    pub reply: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden_invented: Vec<String>,
    #[serde(default)]
    pub small_talk: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KoreanEvalSet {
    pub id: String,
    pub description: String,
    #[serde(default)]
    pub entries: Vec<TermEntry>,
    pub cases: Vec<KoreanEvalCase>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct CheckStats {
    pub check: String,
    pub caught: usize,
    pub corrected_total: usize,
    pub catch_rate: f64,
    pub warned_clean: usize,
    pub clean_total: usize,
    pub false_alarm_rate: f64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct IssueRecall {
    pub kind: IssueKind,
    pub total: usize,
    pub caught_by_any_korean: usize,
    pub catch_rate: f64,
    pub caught_by_matching_check: usize,
    pub matching_catch_rate: f64,
}

/// Aggregate-only report for private labelled sets. Holds zero raw text, IDs, or matched spans.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct KoreanRatesReport {
    pub rates_only: bool,
    pub blocking: bool,
    pub total_cases: usize,
    pub corrected_cases: usize,
    pub clean_cases: usize,
    pub non_korean_script_cases: usize,
    pub checks: Vec<CheckStats>,
    pub issues: Vec<IssueRecall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct KoreanCaseResult {
    pub id: String,
    pub label: KoreanLabel,
    pub issues: Vec<IssueKind>,
    pub applicable_terms: usize,
    pub word_list_hits: Vec<String>,
    pub particle_hits: Vec<String>,
    pub calque_hits: Vec<String>,
    pub translationese_hits: Vec<String>,
    pub invented_hits: Vec<String>,
    pub voice_tell_findings: usize,
    pub any_korean_warned: bool,
    pub korean_script_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct KoreanEvalReport {
    pub set_id: String,
    pub blocking: bool,
    pub total_cases: usize,
    pub corrected_cases: usize,
    pub clean_cases: usize,
    pub non_korean_script_cases: usize,
    pub checks: Vec<CheckStats>,
    pub issues: Vec<IssueRecall>,
    pub cases: Vec<KoreanCaseResult>,
}

impl KoreanEvalReport {
    pub fn into_rates_only(self) -> KoreanRatesReport {
        KoreanRatesReport {
            rates_only: true,
            blocking: self.blocking,
            total_cases: self.total_cases,
            corrected_cases: self.corrected_cases,
            clean_cases: self.clean_cases,
            non_korean_script_cases: self.non_korean_script_cases,
            checks: self.checks,
            issues: self.issues,
        }
    }
}

/// Loads and validates a Korean evaluation set from `path`.
/// When `private` is true, errors omit file paths, raw lines, field names, and values.
pub fn load_set(path: &Path, private: bool) -> Result<KoreanEvalSet, String> {
    let raw = fs::read_to_string(path).map_err(|err| {
        if private {
            format!(
                "could not read private Korean evaluation set ({})",
                err.kind()
            )
        } else {
            format!("could not read {}: {err}", path.display())
        }
    })?;
    let set: KoreanEvalSet = serde_json::from_str(&raw).map_err(|err| {
        if private {
            format!(
                "invalid private Korean evaluation set JSON at line {}, column {}",
                err.line(),
                err.column()
            )
        } else {
            format!("invalid Korean evaluation set {}: {err}", path.display())
        }
    })?;
    validate_set(&set, private)?;
    Ok(set)
}

/// Validates label consistency across a loaded evaluation set.
/// When `private` is true, errors contain zero IDs, labels' text, or case contents.
pub fn validate_set(set: &KoreanEvalSet, private: bool) -> Result<(), String> {
    if set.cases.is_empty() {
        return Err("Korean evaluation set must contain at least one case".to_owned());
    }
    let mut seen = BTreeSet::new();
    for (idx, case) in set.cases.iter().enumerate() {
        let who = |id: &str| {
            if private {
                format!("case #{}", idx + 1)
            } else {
                format!("case {id:?}")
            }
        };
        if case.id.trim().is_empty() {
            return Err(format!("{} has an empty id", who(&case.id)));
        }
        if !seen.insert(case.id.as_str()) {
            return Err(if private {
                "private Korean evaluation set contains a duplicate case id".to_owned()
            } else {
                format!("duplicate case id {:?}", case.id)
            });
        }
        if case.reply.trim().is_empty() {
            return Err(format!("{} has an empty reply", who(&case.id)));
        }
        match case.label {
            KoreanLabel::Corrected => {
                if case
                    .correction
                    .as_deref()
                    .is_none_or(|c| c.trim().is_empty())
                {
                    return Err(format!(
                        "{} is labelled corrected but has no non-empty correction",
                        who(&case.id)
                    ));
                }
            }
            KoreanLabel::Clean => {
                if case.correction.is_some() {
                    return Err(format!(
                        "{} is labelled clean and must not carry a correction",
                        who(&case.id)
                    ));
                }
                if !case.issues.is_empty() {
                    return Err(format!(
                        "{} is labelled clean and must not list issues",
                        who(&case.id)
                    ));
                }
            }
        }
    }
    Ok(())
}

fn rate(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        num as f64 / den as f64
    }
}

fn find_general_particle_mismatches(text: &str) -> Vec<String> {
    let masked = mask_quotes_and_code(text);
    let mut hits = Vec::new();
    for token in masked.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() || !token.chars().all(is_hangul) {
            continue;
        }
        for &(suffix, min_stem) in GENERAL_PARTICLE_SUFFIXES {
            if let Some(stem) = token.strip_suffix(suffix)
                && stem.chars().count() >= min_stem
                && let Some(want) = particle_fix(stem, suffix)
            {
                hits.push(format!("{token} -> {stem}{want}"));
                break;
            }
        }
    }
    hits
}

fn find_calques(text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for term in CALQUE_TERMS {
        for hit in find_term_hits(text, term) {
            hits.push(hit.matched);
        }
    }
    let masked = mask_quotes_and_code(text);
    for (name, re) in CALQUE_PHRASES.iter() {
        if re.is_match(&masked) {
            hits.push((*name).to_owned());
        }
    }
    hits
}

fn find_translationese(text: &str) -> Vec<String> {
    let masked = mask_quotes_and_code(text);
    TRANSLATIONESE_PATTERNS
        .iter()
        .filter(|(_, re)| re.is_match(&masked))
        .map(|(name, _)| (*name).to_owned())
        .collect()
}

fn matching_check_fired(kind: IssueKind, case: &KoreanCaseResult) -> bool {
    match kind {
        IssueKind::WordList => !case.word_list_hits.is_empty(),
        IssueKind::Particle => !case.particle_hits.is_empty(),
        IssueKind::Calque => !case.calque_hits.is_empty(),
        IssueKind::Translationese => !case.translationese_hits.is_empty(),
        IssueKind::InventedTerm => !case.invented_hits.is_empty(),
        IssueKind::VoiceTell => case.voice_tell_findings > 0,
    }
}

/// Evaluates `set` non-blockingly and reports catch rate and false-alarm rate per check.
pub fn evaluate_korean(set: &KoreanEvalSet) -> KoreanEvalReport {
    let tell_rules = TellRules::default();
    let mut results = Vec::with_capacity(set.cases.len());
    let mut corrected_cases = 0usize;
    let mut clean_cases = 0usize;
    let mut non_korean_script_cases = 0usize;
    let mut check_counts: BTreeMap<&str, (usize, usize)> =
        CHECK_ORDER.into_iter().map(|c| (c, (0, 0))).collect();
    let mut issue_counts: BTreeMap<IssueKind, (usize, usize, usize)> = BTreeMap::new();

    for case in &set.cases {
        let applicable = select_for_turn(&set.entries, &case.person, &case.message);
        let mut word_list_hits = Vec::new();
        let mut particle_hits = Vec::new();
        let mut invented_hits = Vec::new();

        for entry in &applicable {
            if let Some(avoid) = entry.avoid.as_deref() {
                for hit in find_term_hits(&case.reply, avoid) {
                    word_list_hits.push(hit.matched);
                }
            }
            for hit in find_term_hits(&case.reply, &entry.use_term) {
                if !hit.particle.is_empty()
                    && let Some(want) = particle_fix(&entry.use_term, &hit.particle)
                {
                    particle_hits.push(format!("{} -> {}{want}", hit.matched, entry.use_term));
                }
            }
        }
        for mismatch in find_general_particle_mismatches(&case.reply) {
            let covered_by_tracked = particle_hits.iter().any(|existing| {
                let (ex_tok, _) = existing.split_once(" -> ").unwrap_or((existing, ""));
                let (cur_tok, _) = mismatch.split_once(" -> ").unwrap_or((&mismatch, ""));
                ex_tok == cur_tok || ex_tok.ends_with(&format!(" {cur_tok}"))
            });
            if !covered_by_tracked {
                particle_hits.push(mismatch);
            }
        }
        let calque_hits = find_calques(&case.reply);
        let translationese_hits = find_translationese(&case.reply);
        for invented in &case.forbidden_invented {
            if !find_term_hits(&case.reply, invented).is_empty() {
                invented_hits.push(invented.clone());
            }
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
        let korean_script_ok = tongue(&case.reply) == Some(Language::Korean);
        if !korean_script_ok {
            non_korean_script_cases += 1;
        }

        let word_warn = !word_list_hits.is_empty();
        let particle_warn = !particle_hits.is_empty();
        let calque_warn = !calque_hits.is_empty();
        let translationese_warn = !translationese_hits.is_empty();
        let invented_warn = !invented_hits.is_empty();
        let any_korean_warned =
            word_warn || particle_warn || calque_warn || translationese_warn || invented_warn;
        let voice_warn = voice_tell_findings > 0;

        let is_corrected = case.label == KoreanLabel::Corrected;
        if is_corrected {
            corrected_cases += 1;
        } else {
            clean_cases += 1;
        }

        for (name, fired) in [
            ("word_list", word_warn),
            ("particle", particle_warn),
            ("calque", calque_warn),
            ("translationese", translationese_warn),
            ("invented_term", invented_warn),
            ("any_korean", any_korean_warned),
            ("voice_tell", voice_warn),
        ] {
            if fired {
                let entry = check_counts.entry(name).or_insert((0, 0));
                if is_corrected {
                    entry.0 += 1;
                } else {
                    entry.1 += 1;
                }
            }
        }

        let res = KoreanCaseResult {
            id: case.id.clone(),
            label: case.label,
            issues: case.issues.clone(),
            applicable_terms: applicable.len(),
            word_list_hits,
            particle_hits,
            calque_hits,
            translationese_hits,
            invented_hits,
            voice_tell_findings,
            any_korean_warned,
            korean_script_ok,
        };

        if is_corrected {
            let unique_issues: BTreeSet<IssueKind> = case.issues.iter().copied().collect();
            for kind in unique_issues {
                let entry = issue_counts.entry(kind).or_insert((0, 0, 0));
                entry.0 += 1;
                if any_korean_warned {
                    entry.1 += 1;
                }
                if matching_check_fired(kind, &res) {
                    entry.2 += 1;
                }
            }
        }

        results.push(res);
    }

    let checks = CHECK_ORDER
        .into_iter()
        .map(|name| {
            let (caught, warned_clean) = check_counts.get(name).copied().unwrap_or((0, 0));
            CheckStats {
                check: name.to_owned(),
                caught,
                corrected_total: corrected_cases,
                catch_rate: rate(caught, corrected_cases),
                warned_clean,
                clean_total: clean_cases,
                false_alarm_rate: rate(warned_clean, clean_cases),
            }
        })
        .collect();

    let issues = issue_counts
        .into_iter()
        .map(|(kind, (total, caught_any, caught_match))| IssueRecall {
            kind,
            total,
            caught_by_any_korean: caught_any,
            catch_rate: rate(caught_any, total),
            caught_by_matching_check: caught_match,
            matching_catch_rate: rate(caught_match, total),
        })
        .collect();

    KoreanEvalReport {
        set_id: set.id.clone(),
        blocking: false,
        total_cases: set.cases.len(),
        corrected_cases,
        clean_cases,
        non_korean_script_cases,
        checks,
        issues,
        cases: results,
    }
}

/// Evaluates `set` and immediately strips all raw text, IDs, and matched spans.
pub fn evaluate_korean_rates_only(set: &KoreanEvalSet) -> KoreanRatesReport {
    evaluate_korean(set).into_rates_only()
}

fn write_summary_tables(
    out: &mut String,
    total_cases: usize,
    corrected_cases: usize,
    clean_cases: usize,
    non_korean_script_cases: usize,
    checks: &[CheckStats],
    issues: &[IssueRecall],
) {
    let _ = writeln!(
        out,
        "Cases: {total_cases} ({corrected_cases} corrected, {clean_cases} clean, {non_korean_script_cases} non-Korean script)\n"
    );
    let _ = writeln!(
        out,
        "| Check | Caught (corrected) | Catch rate | Warned (clean) | False-alarm rate |"
    );
    let _ = writeln!(out, "|---|---:|---:|---:|---:|");
    for c in checks {
        let _ = writeln!(
            out,
            "| `{}` | {}/{} | {:.1}% | {}/{} | {:.1}% |",
            c.check,
            c.caught,
            c.corrected_total,
            c.catch_rate * 100.0,
            c.warned_clean,
            c.clean_total,
            c.false_alarm_rate * 100.0,
        );
    }
    if !issues.is_empty() {
        let _ = writeln!(out, "\n## Recall by issue tag\n");
        let _ = writeln!(
            out,
            "| Issue | Matching check | Matching rate | Any Korean check | Any rate |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|");
        for i in issues {
            let _ = writeln!(
                out,
                "| `{}` | {}/{} | {:.1}% | {}/{} | {:.1}% |",
                i.kind.as_str(),
                i.caught_by_matching_check,
                i.total,
                i.matching_catch_rate * 100.0,
                i.caught_by_any_korean,
                i.total,
                i.catch_rate * 100.0,
            );
        }
    }
}

pub fn format_markdown(report: &KoreanEvalReport) -> String {
    let mut out = format!("# Korean evaluation (`{}`)\n\n", report.set_id);
    write_summary_tables(
        &mut out,
        report.total_cases,
        report.corrected_cases,
        report.clean_cases,
        report.non_korean_script_cases,
        &report.checks,
        &report.issues,
    );
    let _ = writeln!(out, "\n## Cases\n");
    let _ = writeln!(out, "| Id | Label | Checks fired |");
    let _ = writeln!(out, "|---|---|---|");
    for c in &report.cases {
        let mut fired = Vec::new();
        if !c.word_list_hits.is_empty() {
            fired.push(format!("word_list ({})", c.word_list_hits.join(", ")));
        }
        if !c.particle_hits.is_empty() {
            fired.push(format!("particle ({})", c.particle_hits.join(", ")));
        }
        if !c.calque_hits.is_empty() {
            fired.push(format!("calque ({})", c.calque_hits.join(", ")));
        }
        if !c.translationese_hits.is_empty() {
            fired.push(format!(
                "translationese ({})",
                c.translationese_hits.join(", ")
            ));
        }
        if !c.invented_hits.is_empty() {
            fired.push(format!("invented_term ({})", c.invented_hits.join(", ")));
        }
        if c.voice_tell_findings > 0 {
            fired.push(format!("voice_tell ({})", c.voice_tell_findings));
        }
        let label = match c.label {
            KoreanLabel::Corrected => "corrected",
            KoreanLabel::Clean => "clean",
        };
        let summary = if fired.is_empty() {
            "none".to_owned()
        } else {
            fired.join("; ")
        };
        let _ = writeln!(out, "| `{}` | {label} | {summary} |", c.id);
    }
    out
}

pub fn format_rates_markdown(report: &KoreanRatesReport) -> String {
    let mut out = "# Korean evaluation (private, rates only)\n\n".to_owned();
    write_summary_tables(
        &mut out,
        report.total_cases,
        report.corrected_cases,
        report.clean_cases,
        report.non_korean_script_cases,
        &report.checks,
        &report.issues,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_case(
        id: &str,
        label: KoreanLabel,
        issues: Vec<IssueKind>,
        reply: &str,
        correction: Option<&str>,
    ) -> KoreanEvalCase {
        KoreanEvalCase {
            id: id.to_owned(),
            label,
            issues,
            person: "owner:haesol".to_owned(),
            message: "결제 일정 확인해 줘.".to_owned(),
            reply: reply.to_owned(),
            correction: correction.map(str::to_owned),
            forbidden_invented: Vec::new(),
            small_talk: false,
            note: None,
        }
    }

    #[test]
    fn general_particle_scan_flags_post_swap_errors_and_skips_common_words_and_quotes() {
        assert_eq!(
            find_general_particle_mismatches("수정된 단어을 확인했고 파일으로 보냈습니다."),
            vec!["단어을 -> 단어를", "파일으로 -> 파일로"]
        );
        assert_eq!(
            find_general_particle_mismatches("새 칸를 비웠고 메시지은 아직입니다."),
            vec!["칸를 -> 칸을", "메시지은 -> 메시지는"]
        );
        assert!(
            find_general_particle_mismatches(
                "가을 마을 노을과 전문가 결과 경로를 보고 있는 지은 나은 이은 사은품을 챙겼습니다."
            )
            .is_empty()
        );
        assert!(
            find_general_particle_mismatches(
                "원문에는 '단어을'과 `파일으로`가 그대로 남아 있습니다."
            )
            .is_empty()
        );
    }

    #[test]
    fn rates_only_output_omits_all_set_and_case_text() {
        let secret = "SECRET_OWNER_SENTENCE_DO_NOT_LEAK_9941";
        let set = KoreanEvalSet {
            id: "SECRET_SET_ID_77".to_owned(),
            description: "SECRET_DESC_88".to_owned(),
            entries: Vec::new(),
            cases: vec![
                mk_case(
                    "SECRET_CASE_ID_1",
                    KoreanLabel::Corrected,
                    vec![IssueKind::Translationese],
                    &format!("{secret} 이 작업은 시스템에 의해 처리되어집니다."),
                    Some("이 작업은 시스템이 처리합니다."),
                ),
                mk_case(
                    "SECRET_CASE_ID_2",
                    KoreanLabel::Clean,
                    Vec::new(),
                    "목요일 오후 두 시에 잡았습니다.",
                    None,
                ),
            ],
        };
        let rates = evaluate_korean_rates_only(&set);
        let md = format_rates_markdown(&rates);
        let json = serde_json::to_string_pretty(&rates).unwrap();
        for forbidden in [
            secret,
            "SECRET_SET_ID_77",
            "SECRET_DESC_88",
            "SECRET_CASE_ID_1",
            "SECRET_CASE_ID_2",
            "처리되어집니다",
            "잡았습니다",
        ] {
            assert!(!md.contains(forbidden), "md leaked {forbidden}");
            assert!(!json.contains(forbidden), "json leaked {forbidden}");
        }
        assert!(rates.rates_only);
        assert_eq!(rates.corrected_cases, 1);
        assert_eq!(rates.clean_cases, 1);
    }
}
