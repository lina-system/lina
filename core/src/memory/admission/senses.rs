//! Words that state the same thing, so a memory may say "lives" where the person said "reside".
//!
//! A group holds only words that can replace each other without changing the claim. Related words
//! stay apart ("live" and "work", "like" and "love", "wife" and "spouse"): each of them would let
//! outside text supply a detail the person never gave. A paraphrase missing here is still refused,
//! and the agent can keep the fact in the person's own words.

use std::sync::LazyLock;

use regex::Regex;

static GROUPS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        "live[sd]?|living|resid(?:e[sd]?|ing)|dwell(?:s|ing|ed)?|dwelt|거주.*|살(?:아|았|고|며|지).*|산다|삽니다",
        "work(?:s|ed|ing)?|employed|근무.*|일(?:하|한|해|했|합).*",
        "buy(?:s|ing)?|bought|purchas(?:e[sd]?|ing)|구매.*|구입.*|샀.*",
        "beg[aiu]n(?:s|ning)?|start(?:s|ed|ing)?|commenc(?:e[sd]?|ing)",
        "finish(?:es|ed|ing)?|complet(?:e[sd]?|ing)|완료.*|끝(?:내|냈|낸|냅|마).*",
        "mov(?:e[sd]?|ing)|relocat(?:e[sd]?|ing)",
        "repair(?:s|ed|ing)?|fix(?:es|ed|ing)?|수리.*|고(?:치|친|쳐|쳤|칩).*",
        "rent(?:s|ed|ing)?|leas(?:e[sd]?|ing)",
        "help(?:s|ed|ing)?|assist(?:s|ed|ing)?",
        "hat(?:e[sd]?|ing)|detest(?:s|ed|ing)?|loath(?:e[sd]?|ing)",
        "allerg(?:y|ies|ic)|알레르기.*|알러지.*",
        "child|children|kids?|아이|자녀",
        "mother|mom|mum|어머니|엄마",
        "father|dad|아버지|아빠",
        "doctors?|physicians?",
        "cars?|automobiles?|자동차|승용차",
        "films?|movies?",
        "big|large",
    ]
    .iter()
    .map(|words| Regex::new(&format!("^(?:{words})$")).unwrap())
    .collect()
});

pub(super) fn same_sense(a: &str, b: &str) -> bool {
    GROUPS
        .iter()
        .any(|group| group.is_match(a) && group.is_match(b))
}
