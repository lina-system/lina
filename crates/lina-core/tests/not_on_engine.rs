//! The tests of behaviour the engine does not have yet, run on the core's own loop until it has it. Each names its
//! issue.

use lina_mock_magpie as magpie;
mod server;
mod support;

#[path = "not_on_engine/goal.rs"]
mod goal;
#[path = "not_on_engine/goal_read.rs"]
mod goal_read;
#[path = "not_on_engine/voice.rs"]
mod voice;
