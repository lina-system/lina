//! The fields that say who receives a message. The core's approval card names them and the node's gate refuses one the
//! card could not show, so both read this list.

/// The names of a field that says who receives an outward act, in lower case without `_` and `-`. The `about` of its card
/// names all of them.
const RECIPIENTS: [&str; 8] = [
    "to",
    "torecipients",
    "recipient",
    "recipients",
    "cc",
    "ccrecipients",
    "bcc",
    "bccrecipients",
];

/// The fields that hold the message itself, in the same form. Only at the top of a draft and inside these does a field
/// say who receives it: elsewhere `to` may be the end of a range or the language of a translation.
const ENVELOPES: [&str; 5] = ["body", "message", "messages", "mail", "personalizations"];

/// A field's name in lower case without `_` and `-`.
pub fn plain_name(field: &str) -> String {
    field
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The place of a field of this name in the order the card names recipients, or `None` for any other field.
pub fn recipient_rank(field: &str) -> Option<usize> {
    let name = plain_name(field);
    RECIPIENTS.iter().position(|known| *known == name)
}

/// Whether a field of this name holds the message itself.
pub fn is_envelope(field: &str) -> bool {
    ENVELOPES.contains(&plain_name(field).as_str())
}

/// Whether a field of this name says who receives a message.
pub fn names_recipient(field: &str) -> bool {
    recipient_rank(field).is_some()
}
