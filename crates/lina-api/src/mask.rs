// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The last thing every text passes before it leaves the core for an app, the terminal or
//! Telegram: registered secrets and well-known forms of secrets are masked.

use std::fmt;

use lina_channels::sdk::redact;

use crate::json::Json;

const MASK: &str = "[redacted]";

/// Values that no text may show. They have no readable `Debug`.
#[derive(Clone, Default)]
pub struct Secrets(Vec<String>);

impl Secrets {
    /// Blank values are left out, since every text has them.
    pub fn new(values: impl IntoIterator<Item = String>) -> Self {
        let mut values: Vec<_> = values
            .into_iter()
            .filter(|value| !value.trim().is_empty())
            .collect();
        // One secret can be a part of another.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        Self(values)
    }

    pub fn and(self, more: impl IntoIterator<Item = String>) -> Self {
        Self::new(self.0.into_iter().chain(more))
    }

    /// Whether an answer would show `text` with a part left out. The owner cannot approve such a
    /// text, because they do not see what it says.
    pub fn hides(&self, text: &str) -> bool {
        self.mask(text) != text
    }

    pub(crate) fn mask(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in &self.0 {
            if text.contains(secret) {
                text = text.replace(secret, MASK);
            }
        }
        redact(&text)
    }

    /// Masks every text in `value` but not the names by which a client asks again.
    pub(crate) fn mask_json(&self, value: Json) -> Json {
        match value {
            Json::Text(text) => Json::Text(self.mask(&text)),
            Json::List(items) => {
                Json::List(items.into_iter().map(|item| self.mask_json(item)).collect())
            }
            Json::Object(fields) => {
                let mask = |(name, value): (String, Json)| {
                    let value = if is_name(&name) && value.text().is_some() {
                        value
                    } else {
                        self.mask_json(value)
                    };
                    (name, value)
                };
                Json::Object(fields.into_iter().map(mask).collect())
            }
            other => other,
        }
    }

    /// How much of `text` can be masked now: what follows cannot change the mask of that part.
    fn settled(&self, text: &str) -> usize {
        // Longer than the shortest value that a label such as `bearer` hides.
        const NEXT: &str = "0next1next2next3next";
        let Some((start, space)) = text.char_indices().rev().find(|(_, c)| c.is_whitespace())
        else {
            return 0;
        };
        let end = start + space.len_utf8();
        let head = &text[..end];
        // A label, a quote or a key block that is still open would hide what comes next.
        let open = ["", ":", "PRIVATE KEY-----"].iter().any(|opener| {
            let next = format!("{opener}{NEXT}");
            !redact(&format!("{head}{next}")).ends_with(&next)
        });
        let split = self.0.iter().any(|secret| {
            secret
                .char_indices()
                .skip(1)
                .any(|(i, _)| head.ends_with(&secret[..i]))
        });
        if open || split { 0 } else { end }
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secrets({})", self.0.len())
    }
}

fn is_name(field: &str) -> bool {
    matches!(
        field,
        "id" | "key" | "accepted" | "cursor" | "next_before" | "ticket" | "source" | "room"
    ) || field.ends_with("_id")
}

/// Masks a text that comes in pieces. It holds back the end of what it has while that could
/// still turn out to be a part of a secret.
#[derive(Default)]
pub(crate) struct Pieces(String);

impl Pieces {
    pub(crate) fn push(&mut self, secrets: &Secrets, piece: &str) -> Option<String> {
        self.0.push_str(piece);
        let rest = self.0.split_off(secrets.settled(&self.0));
        let ready = std::mem::replace(&mut self.0, rest);
        (!ready.is_empty()).then(|| secrets.mask(&ready))
    }

    /// The rest, once nothing follows.
    pub(crate) fn end(&mut self, secrets: &Secrets) -> Option<String> {
        let rest = std::mem::take(&mut self.0);
        (!rest.is_empty()).then(|| secrets.mask(&rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_never_show_more_than_the_whole_text_does() {
        let secrets = Secrets::new(["correct horse battery".into(), "s3cr3t".into(), " ".into()]);
        let key = format!("ghp_{}", "a1".repeat(18));
        for (text, masked) in [
            (format!("use {key} now"), "use [redacted] now"),
            (
                "say correct horse battery please".into(),
                "say [redacted] please",
            ),
            ("a correct answer".into(), "a correct answer"),
            ("password : hunter2 ok".into(), "password : [redacted] ok"),
            (
                r#"{"api_key": "a b c", "n": 1}"#.into(),
                r#"{"api_key": "[redacted]", "n": 1}"#,
            ),
            (
                "Authorization: Bearer abc.def end".into(),
                "Authorization: [redacted] end",
            ),
            (
                "x -----BEGIN RSA PRIVATE KEY-----\na b\n-----END RSA PRIVATE KEY----- y".into(),
                "x [redacted] y",
            ),
            ("비밀번호： 가나다 끝".into(), "비밀번호： [redacted] 끝"),
            ("it is s3cr3t".into(), "it is [redacted]"),
        ] {
            assert_eq!(secrets.mask(&text), masked);
            for size in 1..=text.chars().count() {
                let mut pieces = Pieces::default();
                let mut shown = String::new();
                let chars: Vec<char> = text.chars().collect();
                for piece in chars.chunks(size) {
                    let piece: String = piece.iter().collect();
                    shown.extend(pieces.push(&secrets, &piece));
                    assert!(masked.starts_with(&shown), "{shown:?} of {masked:?}");
                }
                shown.extend(pieces.end(&secrets));
                assert_eq!(shown, masked, "in pieces of {size}");
            }
        }
        assert_eq!(format!("{secrets:?}"), "Secrets(2)");
    }

    #[test]
    fn ordinary_words_are_shown_as_they_come() {
        let mut pieces = Pieces::default();
        let secrets = Secrets::default();
        assert_eq!(pieces.push(&secrets, "one ").as_deref(), Some("one "));
        assert_eq!(pieces.push(&secrets, "tw"), None);
        assert_eq!(pieces.push(&secrets, "o three").as_deref(), Some("two "));
        assert_eq!(pieces.end(&secrets).as_deref(), Some("three"));
    }
}
