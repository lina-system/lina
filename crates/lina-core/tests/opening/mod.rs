//! What a turn on the engine hears first: one user message, the turn's notes, a blank line, then the turn's stored
//! rows (docs/core/engine.md).

use serde_json::Value;

/// The text the model was sent as this message: a plain string, or its text parts joined; empty for a message with
/// neither.
pub fn text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .into_iter()
            .flatten()
            .map(|part| part["text"].as_str().unwrap())
            .collect(),
    }
}

/// A goal turn's opening message without its notes: from the digest to the end.
#[allow(dead_code, reason = "not every test binary reads a digest")]
pub fn digest(message: &Value) -> String {
    assert_eq!(message["role"], "user", "{message}");
    let text = text(message);
    assert!(text.starts_with("Today is "), "{text}");
    let at = text
        .find("\n\n[LINA goal] ")
        .unwrap_or_else(|| panic!("no digest in {text}"));
    text[at + 2..].to_owned()
}

/// An app turn's opening message as its goals note and the person's message that follows it.
#[allow(dead_code, reason = "only the tests of the goals note split it")]
pub fn noted(message: &Value) -> (String, String) {
    assert_eq!(message["role"], "user", "{message}");
    let text = text(message);
    assert!(text.starts_with("Today is "), "{text}");
    let note = text
        .find("\n\n[LINA note] ")
        .unwrap_or_else(|| panic!("no note in {text}"));
    let said = text
        .find("\n\n[LINA app] ")
        .unwrap_or_else(|| panic!("no message in {text}"));
    (text[note + 2..said].to_owned(), text[said + 2..].to_owned())
}
