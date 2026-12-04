//! The files of the tasks a run's task comes after (lina#1759), as the claim's answer carries them: each file of the
//! last proven or accepted run of each such task, and for a large file its pointer. The runner writes them read-only
//! under `work/after/<task>/`, and the brief names each with the task it came from.

use serde::{Deserialize, Serialize};

use crate::run_skills::{decode, encode};

/// The folder in `work/` that holds them.
pub const FOLDER: &str = "after";

/// One file of a task the run's task comes after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterFile {
    /// The task's number in its goal.
    pub task: i32,
    /// The name its run uploaded it under.
    pub name: String,
    /// Its bytes, or a large file's pointer.
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    pub content: Vec<u8>,
}

impl AfterFile {
    /// Where it lies, relative to `work/`.
    pub fn path(&self) -> String {
        path(self.task, &self.name)
    }
}

pub fn path(task: i32, name: &str) -> String {
    format!("{FOLDER}/{task}/{name}")
}
