//! The originals a tool read (lina#1899): a tool that read one leaves it on its result as a `source` member, as an MCP
//! tool leaves `images`. No turn keeps them yet.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::large_files::POINTER_LIMIT;

const MEMBER: &str = "source";

/// What an original is. memory.sources also has the kinds pasted_text and channel_message, which nothing writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    WebPage,
    File,
    ToolResult,
}

/// What is kept of an original.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    Whole(String),
    /// An original above [`POINTER_LIMIT`]: the digest and size of its bytes, until the large-file store holds it.
    Reference {
        sha256: String,
        bytes: u64,
    },
}

impl Held {
    /// A text kept whole, or by reference when it is above [`POINTER_LIMIT`] bytes. A NUL cannot be stored in a text
    /// column and would fail the transaction that stores the call's row, so it is kept as U+FFFD, as a lossy decode of
    /// invalid bytes would show it. U+FFFD is longer than a NUL, so the limit is that of the text as it is stored.
    pub fn text(text: String) -> Self {
        let text = if text.contains('\0') {
            text.replace('\0', "\u{fffd}")
        } else {
            text
        };
        if text.len() as u64 > POINTER_LIMIT {
            return Self::Reference {
                sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
                bytes: text.len() as u64,
            };
        }
        Self::Whole(text)
    }
}

/// One original a tool read, and where it came from: an address, a path, or the tool's name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Original {
    pub kind: Kind,
    pub origin: String,
    pub held: Held,
}

impl Original {
    /// Leaves the original on a tool's result as its `source` member, which is not part of the result's text.
    pub fn leave(self, result: &mut Value) {
        if let Some(object) = result.as_object_mut() {
            object.insert(
                MEMBER.to_owned(),
                serde_json::to_value(self).expect("an original is plain data"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_above_the_limit_is_kept_by_its_digest_and_never_whole() {
        let text = "x".repeat(POINTER_LIMIT as usize + 1);

        let held = Held::text(text.clone());

        assert_eq!(
            held,
            Held::Reference {
                sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
                bytes: POINTER_LIMIT + 1,
            }
        );
        assert!(matches!(Held::text(text[1..].to_owned()), Held::Whole(_)));
    }

    #[test]
    fn a_text_a_nul_carries_over_the_limit_is_kept_by_reference() {
        let text = format!("{}\0", "x".repeat(POINTER_LIMIT as usize - 1));
        let stored = text.replace('\0', "\u{fffd}");

        let held = Held::text(text);

        assert_eq!(
            held,
            Held::Reference {
                sha256: format!("{:x}", Sha256::digest(stored.as_bytes())),
                bytes: POINTER_LIMIT + 2,
            }
        );
    }

    #[test]
    fn a_nul_is_kept_as_the_replacement_character() {
        assert_eq!(
            Held::text("a\0b".to_owned()),
            Held::Whole("a\u{fffd}b".to_owned())
        );
    }
}
