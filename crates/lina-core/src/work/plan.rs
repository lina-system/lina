//! A goal's plan: its tasks, numbered in the goal, planned until a run proves them done or its agent drops them.

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{GoalId, Grant, Kind, Os, RunId, TaskId, event, goal_stop, lock, run, secrets, touch};
use crate::store::{AgentId, StoreError, Transaction};

/// Numbers the task after the goal's last one; a goal that is not open gets no task.
const ADD: &str = "INSERT INTO work.tasks (task_id, goal_id, n, title, done_when, kind, repo, base, brief, skills,
                                           tool, doer, after, purpose, needs, secrets)
    SELECT $1, g.goal_id, (SELECT coalesce(max(n), 0) + 1 FROM work.tasks WHERE goal_id = g.goal_id),
           $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15
    FROM work.goals g WHERE g.goal_id = $2 AND g.state = 'open'";

const DROP: &str = "UPDATE work.tasks SET state = 'dropped', state_why = $3, state_at = now()
    WHERE task_id = $1 AND goal_id = $2 AND state = 'planned'";

const LINKED: &str = "SELECT goal_id FROM work.goals WHERE task_id = $1";

const LIVE_RUN: &str =
    "SELECT run_id FROM work.runs WHERE task_id = $1 AND state IN ('queued','running')";

#[derive(Clone, Debug)]
pub struct NewTask {
    pub title: String,
    /// What the task is for, in the person's words. A row planned before the column stays null; this
    /// writer always sets it.
    pub purpose: String,
    pub done_when: String,
    pub kind: TaskKind,
    pub brief: String,
    pub skills: Vec<String>,
    pub tool: Option<String>,
    /// The `n` of each task of the goal that must be done first.
    pub after: Vec<i32>,
    /// What the planning agent says this task needs from a machine.
    pub needs: Needs,
    /// The vault items its run needs, by name.
    pub secrets: Vec<secrets::Entry>,
}

/// What a task needs from a machine (docs/design/work-machines.md#what-a-task-needs). A need left out asks nothing, and
/// a need the core does not know does not deserialise.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Needs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<Os>,
    /// The least memory of the machine, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    /// The least memory of the one GPU the run holds, in MiB. A task with it is a batch GPU run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<u64>,
    /// Grants that must all hold on the machine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<Grant>,
    /// A machine that does not go away or restart without warning, for a run of hours.
    #[serde(default, skip_serializing_if = "is_false")]
    pub steady: bool,
    /// A machine with a fast link, for work that moves large files.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fast_link: bool,
}

impl Needs {
    pub fn is_empty(&self) -> bool {
        *self == Needs::default()
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Shaped so the table's rules hold by type: only code names a repository, only other work a doer.
#[derive(Clone, Debug)]
pub enum TaskKind {
    /// Commits on a branch of `repo`, from `base` or the default branch.
    Code { repo: String, base: Option<String> },
    /// Anything else, done by a coding tool or, when `doer` names one, by another character in a linked goal.
    Other { doer: Option<AgentId> },
}

/// Adds tasks to an open goal and drops planned ones with their reasons, cancelling a dropped task's queued or running
/// run and stopping its linked goal with the reason. Returns the ids of the added tasks, in order.
pub async fn plan_change(
    transaction: &Transaction<'_>,
    goal: GoalId,
    add: &[NewTask],
    drop: &[(TaskId, &str)],
) -> Result<Vec<TaskId>, StoreError> {
    lock(transaction).await?;
    let mut added = Vec::new();
    for task in add {
        let id = TaskId(Uuid::new_v4());
        let (kind, repo, base, doer) = match &task.kind {
            TaskKind::Code { repo, base } => ("code", Some(repo.as_str()), base.as_deref(), None),
            TaskKind::Other { doer } => ("other", None, None, doer.as_ref().map(AgentId::as_str)),
        };
        // Only the agent's own needs are joined yet, so the joined needs are its own.
        let needs = json!({"own": task.needs, "joined": task.needs});
        let inserted = transaction
            .execute(
                ADD,
                &[
                    &id.0,
                    &goal.0,
                    &task.title,
                    &task.done_when,
                    &kind,
                    &repo,
                    &base,
                    &task.brief,
                    &task.skills,
                    &task.tool,
                    &doer,
                    &task.after,
                    &task.purpose,
                    &needs,
                    &Json(&task.secrets),
                ],
            )
            .await?;
        if inserted == 0 {
            break;
        }
        event(transaction, Kind::Task, id.0).await?;
        touch(transaction, goal).await?;
        added.push(id);
    }
    for (task, why) in drop {
        if transaction.execute(DROP, &[&task.0, &goal.0, why]).await? == 0 {
            continue;
        }
        event(transaction, Kind::Task, task.0).await?;
        touch(transaction, goal).await?;
        for row in transaction.query(LIVE_RUN, &[&task.0]).await? {
            run::cancel(transaction, RunId(row.get(0))).await?;
        }
        for row in transaction.query(LINKED, &[&task.0]).await? {
            goal_stop(transaction, GoalId(row.get(0)), why).await?;
        }
    }
    Ok(added)
}
