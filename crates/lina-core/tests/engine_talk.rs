//! The talk route of `lina-core serve` with each turn on the real engine (`lina-engine lina`, built from `engine/`),
//! against a test store and the scripted model (lina#117): what the person sees of a turn, held at the frame boundary.
//! The ordinary Rust lane builds no engine and does not build these tests: the target needs the `engine` feature. The
//! `Engine contract` job runs them, with `LINA_ENGINE` set to the binary.

use lina_mock_magpie as magpie;
mod server;
mod support;

#[path = "talk/approval_card.rs"]
mod approval_card;
#[path = "talk/call_records.rs"]
mod call_records;
#[path = "talk/clarify.rs"]
mod clarify;
#[path = "talk/compact.rs"]
mod compact;
#[path = "talk/engine_folder_gone.rs"]
mod engine_folder_gone;
#[path = "talk/engine_images.rs"]
mod engine_images;
#[path = "talk/engine_masks.rs"]
mod engine_masks;
#[path = "talk/engine_mcp_sources.rs"]
mod engine_mcp_sources;
#[path = "talk/engine_mentions.rs"]
mod engine_mentions;
#[path = "talk/engine_scratch.rs"]
mod engine_scratch;
#[path = "talk/engine_sources.rs"]
mod engine_sources;
#[path = "talk/engine_todo.rs"]
mod engine_todo;
#[path = "talk/engine_variants.rs"]
mod engine_variants;
#[path = "talk/failure.rs"]
mod failure;
#[path = "talk/mcp_servers.rs"]
mod mcp_servers;
#[path = "talk/model_calls.rs"]
mod model_calls;
#[path = "talk/question_limit.rs"]
mod question_limit;
#[path = "talk/queue.rs"]
mod queue;
#[path = "talk/secrets_file.rs"]
mod secrets_file;
#[path = "talk/steer.rs"]
mod steer;
#[path = "talk/stop.rs"]
mod stop;
#[path = "talk/stop_cards.rs"]
mod stop_cards;
#[path = "talk/turn.rs"]
mod turn;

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
