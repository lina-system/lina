//! What the model read of a tool call, for the tests of what a turn leaves.

use serde_json::Value;

use super::Magpie;

/// The result of the call `id` as the model read it, once a request carried it.
pub(super) fn result(magpie: &Magpie, id: &str) -> Option<Value> {
    let requests = magpie.requests();
    let messages = requests.iter().flat_map(|request| {
        request.body["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    });
    let content = messages
        .into_iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)?;
    Some(serde_json::from_str(content["content"].as_str().unwrap()).unwrap())
}
