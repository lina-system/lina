//! The talk route of `lina-core serve` with each turn on the real engine (`lina-agent-runtime lina`, built from `agent-runtime/`),
//! against a test store and the scripted model (lina#117): what the person sees of a turn, held at the frame boundary.
//! The ordinary Rust lane builds no engine and does not build these tests: the target needs the `engine` feature. The
//! `Engine contract` job runs them, with `LINA_AGENT_RUNTIME` set to the binary.

use lina_mock_magpie as magpie;
#[allow(dead_code, reason = "each suite uses the calls it needs")]
#[path = "support/passkey.rs"]
mod passkey;
mod server;
mod support;

// What the modules share.
#[allow(dead_code, reason = "the modules use the helpers they need")]
#[allow(unused_macros, reason = "the modules use the macros they need")]
#[macro_use]
#[path = "talk/harness.rs"]
mod harness;
#[allow(unused_imports, reason = "the modules use the helpers they need")]
use harness::*;

include!(concat!(env!("OUT_DIR"), "/talk_modules.rs"));
