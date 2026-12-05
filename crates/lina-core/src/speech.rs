//! How a core event's notice is asked and worded without the agent's voice: the table of kinds whose request is the
//! core's own. A kind not in it is asked in the agent's voice.

use serde_json::Value;

use crate::{channel_notice, tool_notice};

/// What one kind of notice needs: the core's own prompt, the one message of its request, and the sentence the read
/// builds when none was kept. Both functions take the notice's data and the language reference.
pub(crate) struct Speech {
    pub asking: &'static str,
    pub request: fn(&Value, &str) -> String,
    pub sentence: fn(&Value, &str) -> String,
}

const SPEECH: &[(&str, Speech)] = &[
    (
        "tool_failing",
        Speech {
            asking: tool_notice::ASKING,
            request: tool_notice::request,
            sentence: tool_notice::sentence,
        },
    ),
    (
        "channel_failing",
        Speech {
            asking: channel_notice::ASKING,
            request: channel_notice::failing_request,
            sentence: channel_notice::failing_sentence,
        },
    ),
    (
        "channel_silent",
        Speech {
            asking: channel_notice::ASKING,
            request: channel_notice::silent_request,
            sentence: channel_notice::silent_sentence,
        },
    ),
];

pub(crate) fn speech(kind: &str) -> Option<&'static Speech> {
    SPEECH
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, speech)| speech)
}
