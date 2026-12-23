//! Statements that say the same thing, so a memory may say "lives" where the person said "I reside".
//!
//! A paraphrase counts only when the person states it of themselves, in the same tense, in a sentence without a denial,
//! a condition, a question or someone else's words. Verbs with a second meaning ("fixed" a price, "삽니다" for "buys")
//! are left out or need the words around them. A paraphrase missing here is still refused, and the agent can keep the
//! fact in the person's own words.

use std::sync::LazyLock;

use regex::Regex;

/// What the person says after "I", and the same in a memory, one tense a row.
const ENGLISH: &[(&str, &str)] = &[
    ("live|reside|dwell", "lives?|resides?|dwells?"),
    ("lived|resided|dwelt", "lived|resided|dwelt"),
    ("bought|purchased", "bought|purchased"),
    ("began|started|commenced", "began|started|commenced"),
    ("finished|completed", "finished|completed"),
    ("moved|relocated", "moved|relocated"),
    ("helped|assisted", "helped|assisted"),
    ("hate|detest|loathe", "hates?|detests?|loathes?"),
    ("hated|detested|loathed", "hated|detested|loathed"),
];
/// What stands before the verb, and its forms in one tense.
const KOREAN: &[(&str, &str)] = &[
    (r"에\s+", "살아요?|산다|삽니다|거주(?:해요?|한다|합니다)"),
    (
        r"에서?\s+",
        "살았(?:어요?|다|습니다)|거주했(?:어요?|다|습니다)",
    ),
    (
        r"(?:^|\s)",
        "샀(?:어요?|다|습니다)|구[매입]했(?:어요?|다|습니다)",
    ),
    (
        r"에서\s+",
        "일(?:해요?|한다|합니다)|근무(?:해요?|한다|합니다)",
    ),
    (
        r"에서\s+",
        "일했(?:어요?|다|습니다)|근무했(?:어요?|다|습니다)",
    ),
];

static STATED: LazyLock<Vec<(Regex, Regex)>> = LazyLock::new(|| {
    ENGLISH
        .iter()
        .map(|(own, text)| {
            let own = format!(
                r"(?i)\b(?:i|we)\s+(?:(?:now|still|currently|just|recently|already)\s+)?(?:{own})\b"
            );
            let text = format!(r"(?i)\b({text})\b");
            (Regex::new(&own).unwrap(), Regex::new(&text).unwrap())
        })
        .collect()
});
static STATED_KOREAN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    KOREAN
        .iter()
        .map(|(before, forms)| Regex::new(&format!("{before}({forms})(?:[^가-힣]|$)")).unwrap())
        .collect()
});
/// A denial, a condition, a guess, a question or someone else's words.
static UNSURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:not|never|no|nor|without|if|unless|whether|wish|hope|maybe|perhaps|almost|nearly|would|should|could|might|say|says|said|told|asked|wrote|writes|joking|kidding|pretend|pretended|dream|dreamed|dreamt)\b|n['’]t\b|["“”„«‘「『?:]|(?:^|\s)(?:안|못)\s|않|없|아니|만약|거짓|농담|꿈"#,
    )
    .unwrap()
});

/// The words of `text` that repeat, in other words, what the person states of themselves in `own_words`.
pub(super) fn paraphrased<'t>(text: &'t str, own_words: &str) -> Vec<&'t str> {
    let mut words = Vec::new();
    for sentence in own_words.split_inclusive(['.', '!', '?', ';', '\n']) {
        if UNSURE.is_match(sentence) {
            continue;
        }
        let english = STATED
            .iter()
            .filter(|(own, _)| own.is_match(sentence))
            .map(|(_, said)| said);
        let korean = STATED_KOREAN
            .iter()
            .filter(|said| said.is_match(sentence) && !names_another_subject(sentence));
        for said in english.chain(korean) {
            words.extend(
                said.captures_iter(text)
                    .filter_map(|c| c.get(1))
                    .map(|m| m.as_str()),
            );
        }
    }
    words
}

fn names_another_subject(sentence: &str) -> bool {
    const SELF: &[&str] = &["저", "나", "제", "내", "우리", "저희"];
    sentence.split_whitespace().any(|word| {
        let word = word.trim_end_matches(|c| !super::is_hangul(c));
        ["께서", "이", "가", "은", "는"]
            .iter()
            .find_map(|particle| word.strip_suffix(particle))
            .is_some_and(|name| !name.is_empty() && !SELF.contains(&name))
    })
}
