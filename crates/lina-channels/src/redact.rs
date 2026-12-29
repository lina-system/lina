// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Masks well-known forms of secrets before a message can be stored or searched,
//! and before the core shows a text.
//! Psyche's masking rules remain the full set; this is the floor.

use std::ops::Range;

const MASK: &str = "[redacted]";

/// Endings of a name whose value is a secret, without `_` and `-`.
const LABELS: [&str; 18] = [
    "password",
    "passwd",
    "passphrase",
    "pwd",
    "secret",
    "apikey",
    "accesskey",
    "secretkey",
    "privatekey",
    "token",
    "authorization",
    "credential",
    "signature",
    "sig",
    "비밀번호",
    "비번",
    "패스워드",
    "암호",
];

const PREFIXES: [&str; 20] = [
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxa-",
    "xoxb-",
    "xoxp-",
    "xoxr-",
    "xoxs-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "npm_",
    "hf_",
];

/// Masking masked text again changes nothing.
pub fn redact(text: &str) -> String {
    let mut found = vec![];
    private_keys(text, &mut found);
    url_sign_ins(text, &mut found);
    words(text, &mut found);
    found.sort_by_key(|range| range.start);

    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in found {
        if range.start >= at {
            out.push_str(&text[at..range.start]);
            out.push_str(MASK);
        }
        at = at.max(range.end);
    }
    out.push_str(&text[at..]);
    out
}

fn private_keys(text: &str, found: &mut Vec<Range<usize>>) {
    const BEGIN: &str = "-----BEGIN ";
    let mut at = 0;
    while let Some(start) = text[at..].find(BEGIN).map(|i| at + i) {
        let name = start + BEGIN.len();
        let Some(name_end) = text[name..].find("-----").map(|i| name + i) else {
            return;
        };
        at = name_end;
        if text[name..name_end].contains("PRIVATE KEY") {
            // A key cut off before its end is still a key.
            at = text[name_end + 5..]
                .find("-----END ")
                .map(|i| name_end + 5 + i + 9)
                .and_then(|end| text[end..].find("-----").map(|i| end + i + 5))
                .unwrap_or(text.len());
            found.push(start..at);
        }
    }
}

/// `user:password@` in an address.
fn url_sign_ins(text: &str, found: &mut Vec<Range<usize>>) {
    for (scheme, separator) in text.match_indices("://") {
        let start = scheme + separator.len();
        let host = &text[start..];
        let end = host
            .find(|c: char| c.is_whitespace() || "/?#\"'<>".contains(c))
            .unwrap_or(host.len());
        if let Some(at) = host[..end].rfind('@') {
            found.push(start..start + at);
        }
    }
}

/// Tokens known by their shape, and values that follow a label such as `password:`.
fn words(text: &str, found: &mut Vec<Range<usize>>) {
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut at = 0;
    while let Some(start) = text[at..].find(is_word).map(|i| at + i) {
        let end = end_of(text, start, |c| !is_word(c));
        let word = &text[start..end];
        at = end;
        if is_token(word) {
            found.push(start..end);
        } else if let Some(value) = labelled(text, word, end) {
            // Going on behind the value keeps a long chain of labels linear.
            at = value.end;
            found.push(value);
        }
    }
}

fn end_of(text: &str, start: usize, stop: impl FnMut(char) -> bool) -> usize {
    text[start..].find(stop).map_or(text.len(), |i| start + i)
}

fn is_token(word: &str) -> bool {
    let has_digit = || word.bytes().any(|b| b.is_ascii_digit());
    let parts: Vec<usize> = word.split('.').take(4).map(str::len).collect();
    (word.len() >= 16 && has_digit() && PREFIXES.iter().any(|prefix| word.starts_with(prefix)))
        // A JSON Web Token, then a Discord bot token.
        || (word.starts_with("eyJ") && parts.len() == 3 && word.len() >= 30)
        || (word.is_ascii()
            && has_digit()
            && matches!(parts[..], [23..=30, 6..=7, 27..=45]))
}

/// The value behind a secret's label. `after` is where the label ends.
fn labelled(text: &str, label: &str, after: usize) -> Option<Range<usize>> {
    let name: String = label
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect();
    let skip_spaces = |at| end_of(text, at, |c| !matches!(c, ' ' | '\t'));
    let is_scheme = |word: &str| {
        ["bearer", "basic", "bot"]
            .iter()
            .any(|scheme| word.eq_ignore_ascii_case(scheme))
    };

    if name == "bearer" {
        let start = skip_spaces(after);
        let end = end_of(text, start, |c| c.is_whitespace() || "\"',;".contains(c));
        // Short words follow it in ordinary sentences.
        return (start > after && end - start >= 16).then_some(start..end);
    }
    if !LABELS.iter().any(|label| name.ends_with(label)) {
        return None;
    }
    let mut at = after;
    if text[at..].starts_with(['"', '\'']) {
        at += 1;
    }
    at = skip_spaces(at);
    at += text[at..]
        .chars()
        .next()
        .filter(|c| matches!(c, ':' | '=' | '：'))?
        .len_utf8();
    let start = skip_spaces(at);
    if let Some(quote) = text[start..].chars().next().filter(|c| "\"'".contains(*c)) {
        let start = start + 1;
        let mut escaped = false;
        let end = end_of(text, start, |c| {
            let ends = c == '\n' || (c == quote && !escaped);
            escaped_next(&mut escaped, c);
            ends
        });
        return (end > start).then_some(start..end);
    }
    let value_end = |start| end_of(text, start, |c: char| c.is_whitespace() || c == '&');
    let mut end = value_end(start);
    if is_scheme(&text[start..end]) {
        end = value_end(skip_spaces(end));
    }
    (end > start).then_some(start..end)
}

fn escaped_next(escaped: &mut bool, c: char) {
    *escaped = c == '\\' && !*escaped;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked_and_ordinary_text_is_kept() {
        let key = format!("ghp_{}", "a1".repeat(18));
        let jwt = format!("eyJ{0}.{0}.{0}", "a1b2c3d4e5");
        let bot = format!("{}.{}.{}", "Ab1".repeat(8), "Gh1Jk2", "x9".repeat(15));
        for (text, masked) in [
            (format!("key {key}, ok"), "key [redacted], ok"),
            (jwt, "[redacted]"),
            (bot, "[redacted]"),
            ("password: hunter2 ok".into(), "password: [redacted] ok"),
            ("비밀번호：가나다 끝".into(), "비밀번호：[redacted] 끝"),
            (
                r#"{"api_key": "a\"b c", "n": 1}"#.into(),
                r#"{"api_key": "[redacted]", "n": 1}"#,
            ),
            (
                "Authorization: Bearer abc.def".into(),
                "Authorization: [redacted]",
            ),
            (
                "https://me:pw@example.com/a?access_token=abc&b=1".into(),
                "https://[redacted]@example.com/a?access_token=[redacted]&b=1",
            ),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY----- x".into(),
                "[redacted] x",
            ),
            ("-----BEGIN PRIVATE KEY-----\nabc".into(), "[redacted]"),
        ] {
            assert_eq!(redact(&text), masked);
            assert_eq!(redact(masked), masked);
        }
        for kept in [
            "the bearer of bad news",
            "토큰 얘기는 내일 하자",
            "https://example.com/@me",
            "my password is long",
            "a task-list v1.2.3",
        ] {
            assert_eq!(redact(kept), kept);
        }
    }
}
