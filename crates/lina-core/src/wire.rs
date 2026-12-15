//! The core's side of the engine boundary (docs/core/engine.md): the frames and their decoder, the state machine of one
//! session, the pump that starts the engine and moves frames between its pipes and the machine, the session's lines,
//! the lines of conversations from before the engine, and the MCP servers a turn is given.

pub mod before;
pub(crate) mod engines;
pub mod frame;
pub mod kept;
pub mod landlock;
pub mod lines;
pub mod pump;
pub mod servers;
pub mod session;
pub mod worker;
