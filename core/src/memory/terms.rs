//! Scoped Korean term corrections owned by one person and one subject (`lina#1582`).
//!
//! Terminology stays separate from an agent's voice or persona: entries live in
//! `memory.corrections` (`about = 'work'`, `detail.terms`) and enter a turn only as an ephemeral
//! per-request slot when the same person returns to the matching subject.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::permissions::redact;

const MAX_TERM_CHARS: usize = 80;
const MAX_SUBJECT_CHARS: usize = 120;
const MAX_TERM_QUOTE_CHARS: usize = 40;
const SLOT_CHAR_CAP: usize = 1_500;
const SLOT_HEADING: &str = "## Applicable terms for this person and subject";
const SLOT_RULE: &str = "These entries apply to terminology only for this person and subject; keep the agent's own voice and tone unchanged. For any concept without an established term here, explain what it does in plain words without inventing a name.";

const PARTICLES: &[&str] = &[
    "에서는",
    "으로는",
    "이라고",
    "에서의",
    "이라는",
    "부터는",
    "까지는",
    "에게는",
    "한테는",
    "에서",
    "으로",
    "부터",
    "까지",
    "에게",
    "한테",
    "처럼",
    "보다",
    "하고",
    "이나",
    "이랑",
    "라도",
    "라고",
    "은",
    "는",
    "이",
    "가",
    "을",
    "를",
    "에",
    "의",
    "도",
    "만",
    "와",
    "과",
    "로",
    "나",
    "랑",
];

const SUBJECT_STOPWORDS: &[&str] = &[
    "관련",
    "얘기",
    "이야기",
    "대해",
    "대한",
    "부분",
    "경우",
    "쪽",
    "건",
    "것",
    "때",
    "내",
];

const QUOTE_DIRECTIVE_MARKERS: &[&str] = &[
    "대신",
    "말고",
    "바꿔",
    "불러",
    "써 ",
    "써줘",
    "써 줘",
    "쓰라",
    "쓰래",
    "부르라",
    "부르래",
    "사용",
    "표기",
    "instead",
    "call it",
    "do not say",
    "don't say",
    "replace",
];

static RELAY_OR_SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        (?:라고|이라고|라|이라)\s*(?:하더라|하셨|했|해요|하던데|한다더라|전해|들었|적혀|적었|쓰여|나와|말했|보냈)
        | (?:쓰래|부르래|바꾸래|달래|달래요|하래|하래요|라더라|라던데|이래|이래요)
        | (?:에\s*따르면|전달받은|전해\s*들은|공유받은\s*메시지|원문\s*인용|인용\s*[:：]|발췌\s*[:：])
        | (?:자동\s*요약|생성된\s*요약|회의\s*요약|요약\s*결과|요약본|요약\s*[:：]|summary\s*[:：]|generated\s+summary|tl;dr\s*[:：])
        | \b(?:he|she|they)\s+said\b
        | \baccording\s+to\b
        | \bforwarded\b
        | \bquoted\s+from\b
        | \bsum:[0-9a-z-]+
        ",
    )
    .expect("valid relay/summary regex")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TermStatus {
    Active,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermInput {
    #[serde(default)]
    pub avoid: Option<String>,
    #[serde(rename = "use")]
    pub use_term: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TermEntry {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoid: Option<String>,
    #[serde(rename = "use")]
    pub use_term: String,
    pub subject: String,
    pub person: String,
    pub status: TermStatus,
    pub source_uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by_uid: Option<String>,
}

/// Validates a term correction against the owner's own unquoted text in the current message.
/// Short single-term mention quotes (such as `'슬롯' 대신 '시간대'라고 불러 줘`) stay allowed;
/// blockquotes, quoted directives, relayed speech, and generated summaries are refused.
pub fn validate_owner_correction(
    words: &str,
    input: &TermInput,
) -> Result<TermInput, &'static str> {
    let use_term = input.use_term.trim();
    let subject = input.subject.trim();
    let avoid = input
        .avoid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if use_term.is_empty() || use_term.chars().count() > MAX_TERM_CHARS {
        return Err("Give a non-empty term of at most 80 characters in term.use.");
    }
    if subject.is_empty() || subject.chars().count() > MAX_SUBJECT_CHARS {
        return Err("Give a non-empty subject of at most 120 characters in term.subject.");
    }
    if let Some(a) = avoid {
        if a.chars().count() > MAX_TERM_CHARS {
            return Err("Keep term.avoid at 80 characters or fewer.");
        }
        if normalize_term(a) == normalize_term(use_term) {
            return Err("term.avoid and term.use must differ.");
        }
    }
    if redact::would_mask(use_term)
        || redact::would_mask(subject)
        || avoid.is_some_and(redact::would_mask)
    {
        return Err("Term corrections cannot contain secret-like values.");
    }

    let own = owner_authored_text(words);
    if own.trim().is_empty() {
        return Err(
            "A quotation, relayed message, or generated summary cannot create a term preference.",
        );
    }
    if RELAY_OR_SUMMARY.is_match(&own) {
        return Err(
            "A quotation, relayed message, or generated summary cannot create a term preference.",
        );
    }
    if !contains_verbatim(&own, use_term) {
        return Err(
            "term.use must quote the person's own term from this message (do not invent a name).",
        );
    }
    if let Some(a) = avoid
        && !contains_verbatim(&own, a)
    {
        return Err("term.avoid must quote the wording the person rejected in this message.");
    }
    if !subject_matches(subject, &own) {
        return Err("term.subject must match the subject named in the person's message.");
    }
    if subject_tokens(subject).is_empty() {
        return Err("Name the specific subject this term correction applies to.");
    }

    Ok(TermInput {
        avoid: avoid.map(str::to_owned),
        use_term: use_term.to_owned(),
        subject: subject.to_owned(),
    })
}

/// Drops blockquote lines and directive/long quotes while unwrapping short single-term mentions.
fn owner_authored_text(words: &str) -> String {
    let mut kept_lines = Vec::new();
    for line in words.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('>') {
            continue;
        }
        if RELAY_OR_SUMMARY.is_match(trimmed) {
            continue;
        }
        kept_lines.push(unwrap_term_quotes(line));
    }
    kept_lines.join("\n")
}

fn unwrap_term_quotes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        let close = match ch {
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            '`' => Some('`'),
            _ => None,
        };
        let Some(end) = close else {
            out.push(ch);
            continue;
        };
        let mut inner = String::new();
        let mut closed = false;
        for next in chars.by_ref() {
            if next == end {
                closed = true;
                break;
            }
            inner.push(next);
        }
        if !closed {
            // Unmatched apostrophe or quote mark stays intact as ordinary prose.
            out.push(ch);
            out.push_str(&inner);
            continue;
        }
        let lower = inner.to_lowercase();
        let is_directive = QUOTE_DIRECTIVE_MARKERS.iter().any(|m| lower.contains(m));
        let is_long = inner.chars().count() > MAX_TERM_QUOTE_CHARS;
        if is_directive || is_long || RELAY_OR_SUMMARY.is_match(&inner) {
            out.push(' ');
        } else {
            out.push(' ');
            out.push_str(&inner);
            out.push(' ');
        }
    }
    out
}

fn contains_verbatim(haystack: &str, needle: &str) -> bool {
    haystack.contains(needle) || haystack.to_lowercase().contains(&needle.to_lowercase())
}

pub fn normalize_term(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn is_hangul(c: char) -> bool {
    matches!(c, '\u{AC00}'..='\u{D7A3}')
}

/// Strips one trailing Korean particle when enough stem remains.
pub fn strip_particle(token: &str) -> &str {
    for particle in PARTICLES {
        if let Some(stem) = token.strip_suffix(particle) {
            let min_stem = if particle.chars().count() >= 2 { 2 } else { 1 };
            if stem.chars().count() >= min_stem && stem.chars().all(is_hangul) {
                return stem;
            }
        }
    }
    token
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| strip_particle(&s.to_lowercase()).to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn subject_tokens(subject: &str) -> Vec<String> {
    tokens(subject)
        .into_iter()
        .filter(|tok| !SUBJECT_STOPWORDS.contains(&tok.as_str()))
        .collect()
}

fn spaceless_stem(text: &str) -> String {
    tokens(text).concat()
}

/// Returns true when every non-stopword token of `subject` appears in `text`
/// (with Korean particle stripping), or when the spaceless compound stem matches.
pub fn subject_matches(subject: &str, text: &str) -> bool {
    let want = subject_tokens(subject);
    if want.is_empty() {
        return false;
    }
    let have: HashSet<String> = tokens(text).into_iter().collect();
    if want.iter().all(|w| have.contains(w)) {
        return true;
    }
    let compact_want = want.concat();
    let compact_have = spaceless_stem(text);
    compact_want.chars().count() >= 2 && compact_have.contains(&compact_want)
}

/// Selects the active term corrections that apply to `person` and `message_text`.
/// Expects `entries` sorted newest-first so later corrections supersede older ones
/// sharing the same `(normalized subject, normalized avoid/use)`.
pub fn select_for_turn<'a>(
    entries: &'a [TermEntry],
    person: &str,
    message_text: &str,
) -> Vec<&'a TermEntry> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut selected = Vec::new();
    for entry in entries {
        if entry.status != TermStatus::Active || entry.person != person {
            continue;
        }
        if !subject_matches(&entry.subject, message_text) {
            continue;
        }
        let target_key = entry
            .avoid
            .as_deref()
            .map(normalize_term)
            .unwrap_or_else(|| format!("use:{}", normalize_term(&entry.use_term)));
        let key = (normalize_term(&entry.subject), target_key);
        if seen.insert(key) {
            selected.push(entry);
        }
    }
    selected
}

/// Renders the ephemeral per-request terminology slot, keeping terminology separate from voice.
pub fn render_slot(entries: &[&TermEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = format!("{SLOT_HEADING}\n{SLOT_RULE}");
    let mut kept = 0usize;
    for entry in entries {
        let line = match entry.avoid.as_deref() {
            Some(avoid) => format!(
                "\n- For {}: use \"{}\" instead of \"{avoid}\".",
                entry.subject, entry.use_term
            ),
            None => format!("\n- For {}: call it \"{}\".", entry.subject, entry.use_term),
        };
        if out.chars().count() + line.chars().count() > SLOT_CHAR_CAP {
            break;
        }
        out.push_str(&line);
        kept += 1;
    }
    (kept > 0).then_some(out)
}

/// A non-quoted, non-code occurrence of a tracked term with any attached Korean particle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermHit {
    pub start: usize,
    pub end: usize,
    pub matched: String,
    pub particle: String,
}

/// Masks quoted spans and inline/fenced code with spaces while preserving UTF-8 byte offsets.
fn mask_quotes_and_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_fence = false;
    let mut line_start = true;
    while let Some(ch) = chars.next() {
        if line_start && ch == '`' {
            let mut count = 1;
            while chars.peek() == Some(&'`') {
                chars.next();
                count += 1;
            }
            if count >= 3 {
                in_fence = !in_fence;
                for _ in 0..count {
                    out.push(' ');
                }
                line_start = false;
                continue;
            }
            if in_fence {
                for _ in 0..count {
                    out.push(' ');
                }
                line_start = false;
                continue;
            }
            // Inline backtick span.
            out.push(' ');
            for _ in 1..count {
                out.push(' ');
            }
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
                push_blank(&mut out, next);
                if next == '`' {
                    break;
                }
            }
            line_start = false;
            continue;
        }
        if ch == '\n' {
            out.push('\n');
            line_start = true;
            continue;
        }
        line_start = false;
        if in_fence {
            push_blank(&mut out, ch);
            continue;
        }
        let close = match ch {
            '"' => Some('"'),
            '\'' => Some('\''),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            '`' => Some('`'),
            _ => None,
        };
        if let Some(end) = close {
            push_blank(&mut out, ch);
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    line_start = true;
                    break;
                }
                push_blank(&mut out, next);
                if next == end {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_blank(out: &mut String, ch: char) {
    for _ in 0..ch.len_utf8() {
        out.push(' ');
    }
}

/// Finds unquoted occurrences of `term` at a word boundary or followed by a Korean particle.
pub fn find_term_hits(text: &str, term: &str) -> Vec<TermHit> {
    let term = term.trim();
    if term.is_empty() {
        return Vec::new();
    }
    let masked = mask_quotes_and_code(text);
    let mut hits = Vec::new();
    let mut from = 0;
    while let Some(rel) = masked[from..].find(term) {
        let start = from + rel;
        let end = start + term.len();
        from = end;
        let before_ok = masked[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if !before_ok {
            continue;
        }
        let after = &masked[end..];
        let particle = match after.chars().next() {
            None => "",
            Some(c) if !c.is_alphanumeric() => "",
            Some(_) => {
                let Some(p) = PARTICLES.iter().find(|p| {
                    after.strip_prefix(**p).is_some_and(|rest| {
                        rest.chars().next().is_none_or(|c| !c.is_alphanumeric())
                    })
                }) else {
                    continue;
                };
                *p
            }
        };
        let full_end = end + particle.len();
        hits.push(TermHit {
            start,
            end: full_end,
            matched: text[start..full_end].to_owned(),
            particle: particle.to_owned(),
        });
    }
    hits
}

/// Returns the corrected Korean particle when `particle` mismatches the final Hangul batchim
/// of `noun` (e.g. `시간대` + `을` -> `Some("를")`).
pub fn particle_fix(noun: &str, particle: &str) -> Option<&'static str> {
    let last = noun.chars().rev().find(|c| is_hangul(*c))?;
    let jong = (last as u32 - 0xAC00) % 28;
    let has_batchim = jong != 0;
    let is_rieul = jong == 8;
    match particle {
        "은" if !has_batchim => Some("는"),
        "는" if has_batchim => Some("은"),
        "이" if !has_batchim => Some("가"),
        "가" if has_batchim => Some("이"),
        "을" if !has_batchim => Some("를"),
        "를" if has_batchim => Some("을"),
        "과" if !has_batchim => Some("와"),
        "와" if has_batchim => Some("과"),
        "으로" if !has_batchim || is_rieul => Some("로"),
        "로" if has_batchim && !is_rieul => Some("으로"),
        "이랑" if !has_batchim => Some("랑"),
        "랑" if has_batchim => Some("이랑"),
        "이나" if !has_batchim => Some("나"),
        "나" if has_batchim => Some("이나"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(avoid: Option<&str>, use_term: &str, subject: &str) -> TermInput {
        TermInput {
            avoid: avoid.map(str::to_owned),
            use_term: use_term.to_owned(),
            subject: subject.to_owned(),
        }
    }

    #[test]
    fn accepts_owner_correction_with_term_quotes_and_rejects_relay_quote_summary_or_invented() {
        assert!(
            validate_owner_correction(
                "결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
                &input(Some("슬롯"), "시간대", "결제 일정"),
            )
            .is_ok()
        );
        assert!(
            validate_owner_correction(
                "앞으로 청구서에서는 칸 말고 항목으로 써 주세요.",
                &input(Some("칸"), "항목", "청구서"),
            )
            .is_ok()
        );
        for bad in [
            "> 결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.",
            "팀장이 \"결제 일정에서는 슬롯 대신 시간대라고 쓰래\"라고 했어.",
            "민수님이 결제 일정에서는 슬롯 대신 시간대라고 부르래.",
            "자동 요약: 결제 일정에서는 슬롯 대신 시간대를 사용함.",
            "회의 요약: 결제 일정에서는 슬롯 대신 시간대를 쓴다.",
            "팀장님이 결제 일정에서는 '슬롯' 대신 '시간대'라고 했는데 그렇게 써 줘.",
            "결제 일정에서는 '슬롯' 말고 그냥 편하게 설명해 줘.",
        ] {
            assert!(
                validate_owner_correction(bad, &input(Some("슬롯"), "시간대", "결제 일정"))
                    .is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn subject_scope_and_person_scope_exclude_unrelated_turns() {
        let entry = TermEntry {
            id: Uuid::new_v4(),
            avoid: Some("슬롯".into()),
            use_term: "시간대".into(),
            subject: "결제 일정".into(),
            person: "owner:alice".into(),
            status: TermStatus::Active,
            source_uid: "u1".into(),
            ended_at: None,
            ended_by_uid: None,
        };
        assert_eq!(
            select_for_turn(
                &[entry.clone()],
                "owner:alice",
                "이번 주 결제일정 슬롯 확인해 줘"
            )
            .len(),
            1
        );
        assert!(
            select_for_turn(&[entry.clone()], "owner:alice", "여행 일정 슬롯 확인해 줘").is_empty()
        );
        assert!(
            select_for_turn(&[entry], "owner:bob", "이번 주 결제 일정 슬롯 확인해 줘").is_empty()
        );
    }

    #[test]
    fn finds_terms_with_particles_skips_quotes_and_checks_batchim() {
        let hits = find_term_hits(
            "결제 슬롯을 예약했고, 메일에는 '슬롯을 열어'라고 적혔다.",
            "슬롯",
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched, "슬롯을");
        assert_eq!(hits[0].particle, "을");
        assert_eq!(particle_fix("시간대", "을"), Some("를"));
        assert_eq!(particle_fix("시간대", "를"), None);
        assert_eq!(particle_fix("배달", "으로"), Some("로"));
        assert_eq!(particle_fix("일정", "로"), Some("으로"));
        assert!(find_term_hits("슬롯머신 관련 소식입니다.", "슬롯").is_empty());
    }
}
