//! Statements that say the same thing, so a memory may say "lives" where the person said "I reside".
//!
//! Both sides are held to one plain form: the person's sentence starts with "I" and the verb or ends in the Korean verb,
//! and the memory says the same of "the person" in the same tense. A denial, a guess or quoted words anywhere in the
//! message or the memory end it, and what the memory adds must stand in that same sentence. A paraphrase missed here is
//! still refused, and the agent can keep the fact in the person's own words.

use std::sync::LazyLock;

use regex::Regex;

use super::{content_tokens, is_hangul, same_word};

/// What the person says after "I", and what a memory says after "the person".
const ENGLISH: &[(&str, &str)] = &[
    (
        "live in|reside in|dwell in",
        "lives in|resides in|dwells in",
    ),
    (
        "lived in|resided in|dwelt in",
        "lived in|resided in|dwelt in",
    ),
    ("bought|purchased", "bought|purchased"),
    ("began|started|commenced", "began|started|commenced"),
    ("finished|completed", "finished|completed"),
    ("moved to|relocated to", "moved to|relocated to"),
];
/// What stands before the verb, how the person says it and how a memory does. "산다" and "삽니다" also mean "buys", and a
/// price takes 에 as a place does, so they count in a memory alone.
const KOREAN: &[(&str, &str, &str)] = &[
    (
        r"에\s+",
        "살아요?|거주(?:해요?|한다|합니다)",
        "살아요?|산다|삽니다|거주(?:해요?|한다|합니다)",
    ),
    (
        r"에서?\s+",
        "살았(?:어요?|다|습니다)|거주했(?:어요?|다|습니다)",
        "살았(?:어요?|다|습니다)|거주했(?:어요?|다|습니다)",
    ),
    (
        r"\s",
        "샀(?:어요?|다|습니다)|구[매입]했(?:어요?|다|습니다)",
        "샀(?:어요?|다|습니다)|구[매입]했(?:어요?|다|습니다)",
    ),
    (
        r"에서\s+",
        "일(?:해요?|한다|합니다)|근무(?:해요?|한다|합니다)",
        "일(?:해요?|한다|합니다)|근무(?:해요?|한다|합니다)",
    ),
    (
        r"에서\s+",
        "일했(?:어요?|다|습니다)|근무했(?:어요?|다|습니다)",
        "일했(?:어요?|다|습니다)|근무했(?:어요?|다|습니다)",
    ),
];

/// The person's sentence and the memory, one pair a sense.
static STATED: LazyLock<Vec<(Regex, Regex)>> = LazyLock::new(|| {
    let adverb = r"(?:(?:now|still|currently|just|recently|already)\s+)?";
    let english = ENGLISH.iter().map(|(own, text)| {
        (
            format!(r"(?i)^\s*(?:i|we)\s+{adverb}(?:{own})\b"),
            format!(
                r"(?i)^\s*the\s+(?:person|owner|user)\s+{adverb}(?P<verb>{text})\b(?P<rest>.*)$"
            ),
        )
    });
    let korean = KOREAN.iter().map(|(before, own, text)| {
        (
            format!(r"{before}(?:{own})[.!~\s]*$"),
            format!(
                r"^\s*(?:주인|사용자)[은는이가]\s+(?P<rest>.*?{before})(?P<verb>{text})[.!\s]*$"
            ),
        )
    });
    english
        .chain(korean)
        .map(|(own, text)| (Regex::new(&own).unwrap(), Regex::new(&text).unwrap()))
        .collect()
});
/// A denial, a condition, a guess, a joke or someone else's words.
static UNSURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:not|never|no|nor|neither|none|nowhere|hardly|barely|without|if|unless|whether|wish|hope|maybe|perhaps|probably|almost|nearly|would|should|could|might|think|thinks|thought|guess|imagine|suppose|assume|say|says|said|told|asked|wrote|writes|joke|joking|kidding|pretend|pretended|dream|dreamed|dreamt)\b|n['’]t\b|["“”„«‘「『:]|(?:^|\s)(?:안|못)\s|않|없|아니|만약|거짓|농담|꿈|(?:맛|재미|낙)에\s"#,
    )
    .unwrap()
});

/// The words of `text` that repeat, in other words, what the person states of themselves in `own_words`.
pub(super) fn paraphrased<'t>(text: &'t str, own_words: &str) -> Vec<&'t str> {
    if UNSURE.is_match(text) || UNSURE.is_match(own_words) {
        return Vec::new();
    }
    own_words
        .split_inclusive(['.', '!', '?', ';', '\n'])
        .filter(|sentence| !sentence.ends_with('?') && !names_another_subject(sentence))
        .flat_map(|sentence| {
            let said = content_tokens(sentence);
            STATED.iter().filter_map(move |(own, memory)| {
                let found = own.is_match(sentence).then(|| memory.captures(text))??;
                let rest = found.name("rest")?.as_str();
                (!names_another_subject(rest)
                    && content_tokens(rest)
                        .iter()
                        .all(|word| said.iter().any(|own| same_word(word, own))))
                .then(|| found.name("verb").map(|verb| verb.as_str()))?
            })
        })
        .collect()
}

/// Whether a Korean particle marks someone or something other than the person as what the sentence is about.
fn names_another_subject(sentence: &str) -> bool {
    const SELF: &[&str] = &["저", "나", "제", "내", "우리", "저희"];
    sentence.split_whitespace().any(|word| {
        let word = word.trim_end_matches(|c| !is_hangul(c));
        ["께서", "이", "가", "은", "는", "도"]
            .iter()
            .find_map(|particle| word.strip_suffix(particle))
            .is_some_and(|name| !name.is_empty() && !SELF.contains(&name))
    })
}
