//! The core's side of the engine boundary (docs/core/engine.md): the frames and their decoder, the state machine of one
//! session, the shared run contract over that session, the pump that starts the engine and moves frames between its
//! pipes and the machine, and the MCP servers a turn is given.

pub(crate) mod engines;
pub mod frame;
pub mod landlock;
pub mod pump;
pub mod recipients;
pub mod run;
pub mod servers;
pub mod session;
pub mod worker;
