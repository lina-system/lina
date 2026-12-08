//! What the core's own loop does and a turn on the engine does not do yet, for the tests that are targets of their
//! own. Each test names the issue that brings its behaviour to the engine.

use lina_mock_magpie as magpie;
mod server;
mod support;

#[path = "not_on_engine/contract.rs"]
mod contract;
