//! Tests of behaviour a turn on the real engine does not have yet (lina#117), kept running on the core's own loop. Each
//! names its issue; the file goes when that loop does.

use lina_mock_magpie as magpie;
#[allow(dead_code, reason = "these tests use a part of the shared helpers")]
mod server;
mod support;

include!(concat!(env!("OUT_DIR"), "/not_on_engine_mods.rs"));
