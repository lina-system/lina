//! Ending a process group with everything it started: an engine's commands as the core shuts down (crate::wire::pump).

mod group;

pub use group::kill_trees;
