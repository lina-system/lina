//! The talk route of `lina-core serve` (lina#1114): the real binary against a test store and a mock magpie, every
//! streamed frame validated against `AgentTalkEvent` of docs/api/talk-client.yaml.

#[cfg(target_os = "macos")]
mod macos;
use lina_mock_magpie as magpie;
mod server;
mod support;

include!(concat!(env!("OUT_DIR"), "/talk_mods.rs"));

// What both talk targets share. A target uses the helpers its modules need.
#[allow(
    dead_code,
    reason = "each talk target uses the helpers its own modules need"
)]
#[path = "talk/harness.rs"]
mod harness;
#[allow(
    unused_imports,
    reason = "each talk target uses the helpers its own modules need"
)]
use harness::*;
