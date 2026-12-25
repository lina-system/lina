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

pub fn masked(text: &str) -> String {
    // Key blocks first: the patterns for named values would take a block's first marker for a value.
    let text = redact::key_blocks(text);
    once(redact::stored(&mask_credentials_and_numbers(&text)))
}

/// The end of what a program printed, at most `most` bytes: the whole of `text` is masked first. `cut` says that its
/// beginning is already missing. Its first line is then incomplete and is left out, or its first word when it has no
/// other line. A key block without its beginning or its end is masked too. A last line with test totals stays as printed.
pub fn masked_end(text: &str, cut: bool, most: usize) -> String {
    let last = text.trim_end().rfind('\n').unwrap_or(0);
    let (mut body, mut totals) = (text, "");
    if test_totals(text[last..].trim_start_matches('\n')).is_some() {
        (body, totals) = text.split_at(last);
    }
    if cut {
        body = match body.split_once('\n') {
            Some((_, rest)) if !rest.is_empty() => rest,
            _ => body
                .split_once(char::is_whitespace)
                .map_or("", |(_, rest)| rest),
        };
    }
    // A key block may have begun before a cut, or never close.
    let mut open = cut.then_some(0);
    if !cut {
        for marker in redact::KEY_MARKER.captures_iter(body.as_bytes()) {
            open = match &marker[1] {
                b"END" => None,
                _ => open.or(marker.get(0).map(|m| m.start())),
            };
        }
    }
    let (closed, open) = body.split_at(open.unwrap_or(body.len()));
    let mut out = masked(&format!("{closed}{}", redact::cut_key_blocks(open)));
    out.push_str(totals);
    out.split_off(out.ceil_char_boundary(out.len().saturating_sub(most)))
}

/// The passed and failed tests in a line `LINA_TEST_COUNTS <passed> <failed>`.
pub(crate) fn test_totals(line: &str) -> Option<(u64, u64)> {
    let mut words = line.strip_prefix("LINA_TEST_COUNTS ")?.split_whitespace();
    let passed = words.next()?.parse::<u64>().ok()?;
    let failed = words.next()?.parse::<u64>().ok()?;
    words.next().is_none().then_some((passed, failed))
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
        if redact::luhn(&c[0]) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_block_right_after_its_name_is_masked_whole() {
        let begin = "PRIVATE_KEY=-----BEGIN PRIVATE KEY-----\nQk9sQk9s";
        let closed = format!("before\n{begin}\n-----END PRIVATE KEY-----\nafter");
        let mask = "[REDACTED PRIVATE KEY]";
        let shown = format!("before\n{mask}\n{mask}\n{mask}\nafter");
        assert_eq!(masked(&closed), shown);
        assert_eq!(masked(&shown), shown);
        for text in [closed.as_str(), begin] {
            let end = masked_end(text, false, 4096);
            assert!(!end.contains("Qk9s"), "{end}");
            assert_eq!(masked_end(&end, false, 4096), end);
        }
    }
}
