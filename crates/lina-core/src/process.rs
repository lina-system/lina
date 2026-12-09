//! Ending a process group with everything it started: an engine's commands as the engine ends (crate::wire::pump), and
//! the groups a crashed core left (crate::store).

mod group;

pub use group::end_recorded;
pub use group::kill_trees;
