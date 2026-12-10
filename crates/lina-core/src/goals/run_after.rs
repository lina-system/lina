//! Files from predecessor tasks carried in a run claim (`work/after/<task>/`, lina#1759).

use serde::{Deserialize, Serialize};

use crate::goals::run_skills::{decode, encode};

pub const FOLDER: &str = "after";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterFile {
    pub task: i32,
    pub name: String,
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    pub content: Vec<u8>,
}

impl AfterFile {
    pub fn path(&self) -> String {
        path(self.task, &self.name)
    }
}

pub fn path(task: i32, name: &str) -> String {
    format!("{FOLDER}/{task}/{name}")
}
