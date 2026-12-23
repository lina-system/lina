//! The fields that say who receives a message. The core's approval card names them and the node's gate refuses one the
//! card could not show, so both read this list.

/// The names of a field that says who receives an outward act, in lower case without `_` and `-`. The `about` of its card
/// names all of them, also those inside another field.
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

/// The place of a field of this name in the order the card names recipients, or `None` for any other field.
pub fn recipient_rank(field: &str) -> Option<usize> {
    let name: String = field
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect();
    RECIPIENTS.iter().position(|known| *known == name)
}

/// Whether a field of this name says who receives a message.
pub fn names_recipient(field: &str) -> bool {
    recipient_rank(field).is_some()
}
