//! The originals an agent read in a turn (lina#1899): a web page, a file, a tool's result. A tool that read one leaves
//! it on its result as a `source` member, as an MCP tool leaves `images`; the round takes it off before the hooks, the
//! guard or the model see the result, and keeps it in the transaction that stores the call's tool row. So the model
//! reads exactly what it read before, and what was read is kept whole, whether an answer used it or not.
//!
//! On a turn on the engine the tools that read are the engine's own: its `read` frame says what one read, and
//! crate::talk::run keeps it once the call's tool row is stored (docs/core/engine.md).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::large_files::POINTER_LIMIT;
use crate::store::{StoreError, Transaction};
use crate::talk::Turn;

/// A turn keeps an original once however often it reads it (the unique index sources_once), so a repeat adds nothing.
/// The database takes the digest and size of a body itself, so the row can never disagree with the text it holds.
const KEEP_WHOLE: &str = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
    VALUES ($1, $2, $3, $4, $5, encode(sha256(convert_to($6::text, 'UTF8')), 'hex'), octet_length($6::text), $6::text)
    ON CONFLICT DO NOTHING";

const KEEP_REFERENCE: &str =
    "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes)
    VALUES ($1, $2, $3, $4, $5, $6, $7)
    ON CONFLICT DO NOTHING";

const MEMBER: &str = "source";

/// What an original is; the other kinds of memory.sources are written where the person's words are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    WebPage,
    File,
    ToolResult,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebPage => "web_page",
            Self::File => "file",
            Self::ToolResult => "tool_result",
        }
    }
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

    /// Takes the `source` member off a result; None when the tool left none.
    pub fn take(result: &mut Value) -> Option<Self> {
        let member = result.as_object_mut()?.remove(MEMBER)?;
        serde_json::from_value(member).ok()
    }
}

/// Leaves a result as the original its own tool read: the text the model would read of it with no budget.
pub fn leave_result(result: &mut Value, tool: &str) {
    let held = Held::text(result.to_string());
    Original {
        kind: Kind::ToolResult,
        origin: tool.to_owned(),
        held,
    }
    .leave(result);
}

/// Keeps an original, linked to the stored message that carried it into the conversation. An original the turn kept
/// already adds nothing.
pub async fn keep(
    transaction: &Transaction<'_>,
    turn: &Turn,
    message_id: i64,
    original: &Original,
) -> Result<(), StoreError> {
    let (agent, kind) = (turn.agent.as_str(), original.kind.as_str());
    match &original.held {
        Held::Whole(text) => {
            transaction
                .execute(
                    KEEP_WHOLE,
                    &[&agent, &turn.id, &message_id, &kind, &original.origin, text],
                )
                .await?;
        }
        Held::Reference { sha256, bytes } => {
            transaction
                .execute(
                    KEEP_REFERENCE,
                    &[
                        &agent,
                        &turn.id,
                        &message_id,
                        &kind,
                        &original.origin,
                        sha256,
                        &(*bytes as i64),
                    ],
                )
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_original_left_on_a_result_is_taken_off_whole() {
        let original = Original {
            kind: Kind::WebPage,
            origin: "https://example.test/a".to_owned(),
            held: Held::Whole("the page".to_owned()),
        };
        let mut result = json!({"result": "the page"});

        original.clone().leave(&mut result);
        let taken = Original::take(&mut result);

        assert_eq!(taken, Some(original));
        assert_eq!(result, json!({"result": "the page"}));
        assert_eq!(Original::take(&mut result), None);
    }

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
