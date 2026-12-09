//! Tests of behaviour a turn on the real engine does not have yet (lina#117), kept running on the core's own loop. Each
//! names its issue; the file goes when that loop does.

use lina_mock_magpie as magpie;
#[allow(dead_code, reason = "these tests use a part of the shared helpers")]
mod server;
mod support;

// By #[path]: a bare `mod questions;` would load tests/questions.rs, a test binary of its own.
#[path = "not_on_engine/contract.rs"]
mod contract;
#[path = "not_on_engine/goal.rs"]
mod goal;
#[path = "not_on_engine/goal_read.rs"]
mod goal_read;
#[path = "not_on_engine/questions.rs"]
mod questions;
#[path = "not_on_engine/voice.rs"]
mod voice;
