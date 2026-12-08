//! The core's side of the engine boundary (docs/core/engine.md): the frames and their decoder, the state machine of one
//! session, the pump that starts the engine and moves frames between its pipes and the machine, the session's lines,
//! and the lines of conversations from before the engine.

pub mod before;
pub mod frame;
pub mod kept;
pub mod landlock;
pub mod lines;
pub mod pump;
pub mod session;
