//! Statements that say the same thing, so a memory may say "lives" where the person said "I reside".
//!
//! Both sides are held to one plain form: the person's sentence starts with "I" and the verb or ends in the Korean verb,
//! and the memory says the same of "the person" in the same tense. Beside the verb both read the same, word for word, so a
//! memory neither adds a detail nor drops one such as "from next month". A denial, a guess or quoted words anywhere in the
//! message or the memory end it. A paraphrase missed here is still refused, and the agent can keep the fact in the
//! person's own words.

use std::sync::LazyLock;

use regex::Regex;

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
/// What stands before the verb, how the person says it and how a memory does. 살다 also means to survive or to live for
/// something, and "산다" and "삽니다" also mean "buys", so it counts in a memory alone.
const KOREAN: &[(&str, &str, &str)] = &[
    (
        r"에\s+",
        "거주(?:해요?|한다|합니다)",
        "살아요?|산다|삽니다|거주(?:해요?|한다|합니다)",
    ),
    (
        r"에서?\s+",
        "거주했(?:어요?|다|습니다)",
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

/// How the person names themselves in Korean, without the particle.
const SELF: &[&str] = &["저", "나", "제", "내"];

/// The person's sentence and the memory, one pair a sense.
static STATED: LazyLock<Vec<(Regex, Regex)>> = LazyLock::new(|| {
    let english = ENGLISH.iter().map(|(own, text)| {
        (
            format!(
                r"(?i)^\s*i\s+(?:(?:now|still|currently|just|recently|already)\s+)?(?:{own})\b(?P<rest>.*)"
            ),
            format!(r"(?i)^\s*the\s+(?:person|owner|user)\s+(?P<verb>{text})\b(?P<rest>.*)$"),
        )
    });
    let korean = KOREAN.iter().map(|(before, own, text)| {
        (
            format!(r"^(?P<rest>.*?{before})(?:{own})[.!~\s]*$"),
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
        r#"(?i)\b(?:not|never|no|nor|neither|none|nowhere|hardly|barely|without|if|unless|whether|wish|hope|maybe|perhaps|probably|almost|nearly|would|should|could|might|think|thinks|thought|guess|imagine|suppose|assume|say|says|said|told|asked|wrote|writes|joke|joking|kidding|pretend|pretended|dream|dreamed|dreamt)\b|n['’]t\b|["“”„«‘「『:]|(?:^|\s)(?:안|못)\s|않|없|아니|만약|거짓|농담|꿈"#,
    )
    .unwrap()
});

/// The verb of `text` when it repeats, in other words, what the person states of themselves in `own_words`.
pub(super) fn paraphrased<'t>(text: &'t str, own_words: &str) -> Vec<&'t str> {
    /// A full stop inside "9.50" ends no sentence.
    static SENTENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s).+?(?:[.!?;]+(?:\s|$)|\n|$)").unwrap());
    if UNSURE.is_match(text) || UNSURE.is_match(own_words) {
        return Vec::new();
    }
    SENTENCE
        .find_iter(own_words)
        .map(|sentence| sentence.as_str())
        .filter(|sentence| !sentence.trim_end().ends_with('?'))
        .flat_map(|sentence| {
            STATED.iter().filter_map(move |(own, memory)| {
                let said = own.captures(sentence)?;
                let found = memory.captures(text)?;
                let mut own_rest = words(said.name("rest")?.as_str());
                if own_rest
                    .first()
                    .is_some_and(|word| SELF.contains(&word.as_str()))
                {
                    own_rest.remove(0);
                }
                (own_rest == words(found.name("rest")?.as_str()))
                    .then(|| found.name("verb").map(|verb| verb.as_str()))?
            })
        })
        .collect()
}

/// The words of a text in order, without the punctuation around them and a Korean subject or object particle. Other
/// particles stay: 부터 (since) and 까지 (until) are different claims.
fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| word.trim_matches(['.', ',', '!', '?', ';', '~']))
        .filter(|word| !word.is_empty())
        .map(|word| {
            let stem = word.strip_suffix(['은', '는', '이', '가', '을', '를']);
            stem.filter(|stem| !stem.is_empty())
                .unwrap_or(word)
                .to_lowercase()
        })
        .collect()
}
