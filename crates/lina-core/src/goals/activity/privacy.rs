use crate::permissions::redact;
use regex::{Captures, Regex};
use std::sync::LazyLock;

fn once(mut text: String) -> String {
    let twice = format!("{0}{0}", redact::SECRET);
    while text.contains(&twice) {
        text = text.replace(&twice, redact::SECRET);
    }
    text
}

const CREDENTIAL_NAMES: &str = "pass(?:word|wd|phrase)?|pw|pin|token|secret|api[-_]?key|access[-_]?key|private[-_]?key|auth|otp|credential|cvv|cvc|iban|account(?:[-_]?(?:number|no))?|card(?:[-_]?(?:number|no))?";

static FLAG_VALUES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)((?:^|\s)--?(?:[a-z0-9]+[-_])*(?:{CREDENTIAL_NAMES})(?:[-_][a-z0-9]+)*(?:=|[ \t]+))("[^"]*"|'[^']*'|[^\s"']+)"#
    ))
    .unwrap()
});
static ASSIGNED_VALUES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(\b(?:[a-z0-9]+_)*(?:{CREDENTIAL_NAMES})(?:_[a-z0-9]+)*=)("[^"]*"|'[^']*'|[^\s"']+)"#
    ))
    .unwrap()
});
static USER_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)((?:^|\s)(?:-u|--user|--proxy-user)(?:=|[ \t]+))("[^"]*:[^"]*"|'[^']*:[^']*'|[^\s"':]+:[^\s"']*)"#).unwrap()
});
static SCHEME_CREDENTIAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(bearer|basic)([ \t]+)[A-Za-z0-9._~+/=-]{8,}").unwrap());
static LABELLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(\b(?:account(?:[ \t]*(?:number|no\.?|#))?|acct|routing(?:[ \t]*number)?|iban|swift|bic|card(?:[ \t]*number)?|",
        r"cvv|cvc|ssn|pin|otp|passcode|(?:one[- ]time|verification|security|login|sms|auth)[ \t]*(?:code|passcode|password|pin)|",
        "\u{acc4}\u{c88c}(?:\u{bc88}\u{d638})?|\u{ce74}\u{b4dc}(?:\u{bc88}\u{d638})?|\u{c778}\u{c99d}(?:\u{bc88}\u{d638}|\u{cf54}\u{b4dc})|",

        r"\u{c8fc}\u{bbfc}(?:\u{b4f1}\u{b85d})?\u{bc88}\u{d638})",
        r"(?:[ \t]*[:=#][ \t]*|[ \t]+))([A-Za-z0-9][A-Za-z0-9-]{3,})"
    ))
    .unwrap()
});
static IBAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b").unwrap());
static CARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d(?:[ -]?\d){12,18}\b").unwrap());

fn luhn(digits: &str) -> bool {
    let numbers: Vec<u32> = digits.chars().filter_map(|c| c.to_digit(10)).collect();
    let sum: u32 = numbers
        .iter()
        .rev()
        .enumerate()
        .map(|(at, &d)| match (at % 2, d * 2) {
            (1, doubled) if doubled > 9 => doubled - 9,
            (1, doubled) => doubled,
            _ => d,
        })
        .sum();
    (13..=19).contains(&numbers.len()) && sum.is_multiple_of(10)
}

pub(super) fn masked(text: &str) -> String {
    once(redact::stored(&mask_credentials_and_numbers(text)))
}

fn mask_credentials_and_numbers(text: &str) -> String {
    let secret = redact::SECRET;
    let keep_mask = |caps: &Captures| format!("{}{secret}", &caps[1]);
    let text = FLAG_VALUES.replace_all(text, keep_mask);
    let text = ASSIGNED_VALUES.replace_all(&text, keep_mask);
    let text = USER_PASSWORD.replace_all(&text, keep_mask);
    let text =
        SCHEME_CREDENTIAL.replace_all(&text, |c: &Captures| format!("{}{}{secret}", &c[1], &c[2]));
    let text = IBAN.replace_all(&text, secret);
    let text = CARD.replace_all(&text, |c: &Captures| {
        if luhn(&c[0]) {
            secret.to_owned()
        } else {
            c[0].to_owned()
        }
    });
    LABELLED
        .replace_all(&text, |c: &Captures| {
            if c[2].chars().any(|ch| ch.is_ascii_digit()) {
                format!("{}{secret}", &c[1])
            } else {
                c[0].to_owned()
            }
        })
        .into_owned()
}
