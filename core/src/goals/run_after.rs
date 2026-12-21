//! Files from predecessor tasks carried in a run claim (`work/after/<task>/`, lina#1759).

use serde::{Deserialize, Serialize};

use crate::goals::run_skills::{decode, encode};
use crate::store::{StoreError, Transaction};

pub(crate) struct Diff {
    pub task: i32,
    pub repo: String,
    pub base: String,
    pub head: String,
    pub result: Option<String>,
}

/// The check belongs to the accepted run. Both branch tips can move after that check.
pub(crate) async fn submitted(
    tx: &Transaction<'_>,
    goal: super::GoalId,
    task: i32,
) -> Result<Option<Diff>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT p.repo, c.base_tip, c.head, r.result FROM goals.tasks t
         JOIN goals.runs r USING (task_id)
         JOIN goals.pull_request_checks c ON c.run_id = r.run_id AND c.head = r.head
         JOIN goals.pull_requests p USING (pull_request_id)
         WHERE t.goal_id = $1 AND t.n = $2 AND t.kind = 'code' AND t.state = 'done'
           AND r.state = 'accepted' AND c.name = 'merges' AND c.passed AND c.base_tip IS NOT NULL",
            &[&goal.0, &task],
        )
        .await?;
    Ok(row.map(|r| Diff {
        task,
        repo: r.get(0),
        base: r.get(1),
        head: r.get(2),
        result: r.get(3),
    }))
}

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
