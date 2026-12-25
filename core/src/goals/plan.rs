//! A goal's plan: numbered tasks, node needs, and plan changes.

use serde::{Deserialize, Serialize};
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{
    GoalId, Kind, Output, PlannedKind, RunId, RunWhen, TaskId, TodoId, Uses, deadline, emit,
    exec_hit, goal_stop, lock, run, steps,
};
use crate::goals::handoff::{Outward, Proof};
use crate::goals::node_tools;
use crate::memory::impact;
use crate::nodes::{GpuVendor, Grant, Os};
use crate::permissions::secrets;
use crate::store::{AgentId, StoreError, Transaction};

/// `added_turn` and `dropped_turn` name the turn that saved the change, none outside a turn (lina#827).
const ADD: &str = "INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, repo, base, brief, skills,
                                           tool, doer, after, purpose, needs, secrets, added_turn, proof, outward)
    SELECT $1, g.goal_id, (SELECT coalesce(max(n), 0) + 1 FROM goals.tasks WHERE goal_id = g.goal_id),
           $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18
    FROM goals.goals g WHERE g.goal_id = $2 AND g.state = 'open'";
const DROP: &str =
    "UPDATE goals.tasks SET state = 'dropped', state_why = $3, state_at = now(), dropped_turn = $4
    WHERE task_id = $1 AND goal_id = $2 AND state = 'planned'";
const LINKED: &str = "SELECT goal_id FROM goals.goals WHERE task_id = $1";
const HOLD: &str =
    "UPDATE goals.tasks SET held_by = held_by || $2::uuid[] WHERE task_id = ANY($1::uuid[])";
const LIVE_RUN: &str =
    "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state IN ('queued','running')";

#[derive(Clone, Debug)]
pub struct NewTask {
    pub title: String,
    pub purpose: String,
    pub done_when: String,
    pub kind: TaskKind,
    pub brief: String,
    pub skills: Vec<String>,
    pub tool: Option<String>,
    pub after: Vec<i32>,
    pub needs: TaskNeeds,
    pub secrets: Vec<secrets::Entry>,
    pub proof: Vec<Proof>,
    pub outward: Vec<Outward>,
}

/// Unknown fields are rejected so unrecognised needs never silently drop.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Needs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<Os>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vendor: Option<GpuVendor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<Grant>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub steady: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fast_link: bool,
    /// The person asked to look at this task's web result while its run runs (docs/core/preview.md).
    #[serde(default, skip_serializing_if = "is_false")]
    pub preview: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedsConflict {
    Os(Os, Os),
    GpuVendor(GpuVendor, GpuVendor),
}

impl NeedsConflict {
    pub fn describe(self, source: &str) -> String {
        match self {
            Self::Os(held, other) => format!(
                "{source} needs os {}, and the task already needs os {}",
                other.as_str(),
                held.as_str()
            ),
            Self::GpuVendor(held, other) => format!(
                "{source} needs gpu_vendor {}, and the task already needs gpu_vendor {}",
                other.as_str(),
                held.as_str()
            ),
        }
    }
}

impl Needs {
    pub const NONE: Needs = Needs {
        os: None,
        memory: None,
        gpu_memory: None,
        gpu_vendor: None,
        permissions: Vec::new(),
        steady: false,
        fast_link: false,
        preview: false,
    };

    pub fn is_empty(&self) -> bool {
        *self == Needs::default()
    }

    pub fn with(&self, other: &Needs) -> Result<Needs, NeedsConflict> {
        let os = match (self.os, other.os) {
            (Some(mine), Some(theirs)) if mine != theirs => {
                return Err(NeedsConflict::Os(mine, theirs));
            }
            (mine, theirs) => mine.or(theirs),
        };
        let gpu_vendor = match (self.gpu_vendor, other.gpu_vendor) {
            (Some(mine), Some(theirs)) if mine != theirs => {
                return Err(NeedsConflict::GpuVendor(mine, theirs));
            }
            (mine, theirs) => mine.or(theirs),
        };
        let mut permissions = self.permissions.clone();
        for grant in &other.permissions {
            if !permissions.contains(grant) {
                permissions.push(*grant);
            }
        }
        Ok(Needs {
            os,
            memory: self.memory.max(other.memory),
            gpu_memory: self.gpu_memory.max(other.gpu_memory),
            gpu_vendor,
            permissions,
            steady: self.steady || other.steady,
            fast_link: self.fast_link || other.fast_link,
            // Only the task's own needs ask for a preview: a tool or a skill never turns it on.
            preview: self.preview,
        })
    }

    pub fn with_tool(&self, tool: Option<&str>) -> Result<Needs, String> {
        let Some(tool) = tool else {
            return Ok(self.clone());
        };
        self.with(&node_tools::needs(tool))
            .map_err(|conflict| conflict.describe(&format!("the tool {tool}")))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct TaskNeeds {
    /// The single owner message cited by the plan call that added this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<i64>,
    /// Earlier task number whose result this revision must replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<i32>,
    /// Accepted code task whose checked diff this worker reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_of: Option<i32>,
    #[serde(default)]
    pub own: Needs,
    #[serde(default)]
    pub joined: Needs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_kit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_size: Option<String>,
    /// Suppresses automatic agent wake-ups after a standalone `shell` task finishes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_wake: bool,
    /// The only files and folders a code task's branch may change, relative to the repository root; any when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Marks a `Condition::Url` task as a mutable published result that must be rechecked at delivery (lina#1688).
    #[serde(default, skip_serializing_if = "is_false")]
    pub at_delivery: bool,
    /// Latest persisted delivery-time recheck outcome for an `at_delivery` URL task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_check: Option<super::recheck::DeliveryCheck>,
    /// The kind the plan named; [`apply_plan_change`] fills it for a task added without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_kind: Option<PlannedKind>,
    /// The typed fields a run of this task records for later steps (lina#675).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// What this task takes from the tasks in its `after`, each compared by the core with a field of its own outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<Uses>,
    /// The tasks in its `after` that it only waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_only: Vec<i32>,
    /// The condition on an earlier step's outputs this task starts on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_when: Option<RunWhen>,
    /// The signed-in browser profile the task's run gets (lina#168).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<super::browser_profiles::Need>,
}

impl TaskNeeds {
    pub fn own(needs: Needs) -> Self {
        TaskNeeds {
            joined: needs.clone(),
            own: needs,
            ..TaskNeeds::default()
        }
    }

    pub fn planned(own: Needs, tool: Option<&str>) -> Result<Self, String> {
        Ok(TaskNeeds {
            joined: own.with_tool(tool)?,
            own,
            ..TaskNeeds::default()
        })
    }

    pub fn standalone_shell(own: Needs) -> Result<Self, String> {
        let mut needs = Self::planned(own, Some(node_tools::SHELL))?;
        needs.no_wake = true;
        Ok(needs)
    }

    pub(crate) fn with_metadata_from(mut self, previous: &Self) -> Self {
        self.replaces = previous.replaces;
        self.review_of = previous.review_of;
        self.instruction = previous.instruction;
        self.work_kit = previous.work_kit.clone();
        self.work_size = previous.work_size.clone();
        self.no_wake = previous.no_wake;
        self.paths = previous.paths.clone();
        self.at_delivery = previous.at_delivery;
        self.delivery_check = previous.delivery_check.clone();
        self.planned_kind = previous.planned_kind;
        self.outputs = previous.outputs.clone();
        self.uses = previous.uses.clone();
        self.order_only = previous.order_only.clone();
        self.run_when = previous.run_when.clone();
        self.browser = previous.browser;
        self
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug)]
pub enum TaskKind {
    Code { repo: String, base: Option<String> },
    Other { doer: Option<AgentId> },
}

pub async fn plan_change(
    transaction: &Transaction<'_>,
    goal: GoalId,
    add: &[NewTask],
    drop: &[(TaskId, &str)],
) -> Result<Vec<TaskId>, StoreError> {
    apply_plan_change(transaction, goal, add, drop, None).await
}

/// Makes `tasks` wait on each of `todos` (lina#572): no run of theirs is queued while crate::goals::drive::task_held
/// says they wait.
pub async fn tasks_hold(
    transaction: &Transaction<'_>,
    tasks: &[TaskId],
    todos: &[TodoId],
) -> Result<(), StoreError> {
    let tasks: Vec<Uuid> = tasks.iter().map(|t| t.0).collect();
    let todos: Vec<Uuid> = todos.iter().map(|t| t.0).collect();
    transaction.execute(HOLD, &[&tasks, &todos]).await?;
    Ok(())
}

/// [`plan_change`] saved by the goal turn `turn`, which each added and dropped task names.
/// `deadlines`, when non-empty, supplies an optional milestone and lead binding per added task
/// and calls [`deadline::bind`] after each task ID exists.
pub async fn plan_change_in(
    transaction: &Transaction<'_>,
    goal: GoalId,
    add: &[NewTask],
    drop: &[(TaskId, &str)],
    turn: Option<Uuid>,
    deadlines: &[Option<deadline::DeadlineSpec>],
) -> Result<Vec<TaskId>, deadline::DeadlineError> {
    if !deadlines.is_empty() && deadlines.len() != add.len() {
        return Err(deadline::DeadlineError::MismatchedDeadlines {
            expected: add.len(),
            got: deadlines.len(),
        });
    }
    let milestones: Vec<_> = deadlines.iter().flatten().map(|d| d.milestone).collect();
    if !milestones.is_empty() {
        // Before the goal's row: an index has the graph lock alone when it reaches that row.
        lock(transaction).await?;
        impact::lock_bindings(transaction, &[], &milestones).await?;
    }
    let added = apply_plan_change(transaction, goal, add, drop, turn).await?;
    for (id, spec) in added.iter().zip(deadlines) {
        if let Some(spec) = spec {
            deadline::bind(
                transaction,
                *id,
                spec.milestone,
                spec.lead,
                spec.reminder_lead,
                spec.reminder_at,
            )
            .await?;
        }
    }
    Ok(added)
}

async fn apply_plan_change(
    transaction: &Transaction<'_>,
    goal: GoalId,
    add: &[NewTask],
    drop: &[(TaskId, &str)],
    turn: Option<Uuid>,
) -> Result<Vec<TaskId>, StoreError> {
    lock(transaction).await?;
    let work_plan = transaction
        .query_opt(
            "SELECT work_kit, work_size FROM goals.goals WHERE goal_id = $1",
            &[&goal.0],
        )
        .await?;
    let goal_work_kit: Option<String> = work_plan.as_ref().and_then(|r| r.get(0));
    let goal_work_size: Option<String> = work_plan.as_ref().and_then(|r| r.get(1));
    let mut added = Vec::new();
    let mut changed = false;
    for task in add {
        let id = TaskId(Uuid::new_v4());
        let (kind, repo, base, doer) = match &task.kind {
            TaskKind::Code { repo, base } => ("code", Some(repo.as_str()), base.as_deref(), None),
            TaskKind::Other { doer } => ("other", None, None, doer.as_ref().map(AgentId::as_str)),
        };
        let mut needs = task.needs.clone();
        needs.planned_kind.get_or_insert(match task.kind {
            TaskKind::Code { .. } => PlannedKind::Code,
            TaskKind::Other { .. } => PlannedKind::Other,
        });
        if needs.work_kit.is_none() {
            needs.work_kit = goal_work_kit.clone();
        }
        if needs.work_size.is_none() {
            needs.work_size = goal_work_size.clone();
        }
        let inserted = exec_hit(
            transaction,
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
                &Json(&needs),
                &Json(&task.secrets),
                &turn,
                &Json(&task.proof),
                &Json(&task.outward),
            ],
        )
        .await?;
        if !inserted {
            break;
        }
        if let Some(old_n) = needs.replaces
            && let Some(old_row) = transaction
                .query_opt(
                    "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND n = $2",
                    &[&goal.0, &old_n],
                )
                .await?
        {
            let old = TaskId(old_row.get(0));
            super::ledger::sync_replacement_for_task(
                transaction,
                goal,
                old,
                id,
                &task.purpose,
                needs.instruction,
            )
            .await?;
            super::prepare::hand_over(transaction, old, id).await?;
        }
        emit(transaction, Kind::Task, id.0, Some(goal.0)).await?;
        added.push(id);
        changed = true;
    }
    for (task, why) in drop {
        if !exec_hit(transaction, DROP, &[&task.0, &goal.0, why, &turn]).await? {
            continue;
        }
        changed = true;
        super::ledger::mark_request_task_deleted(transaction, *task, why).await?;
        super::connection::dropped(transaction, goal, *task).await?;
        emit(transaction, Kind::Task, task.0, Some(goal.0)).await?;
        for row in transaction.query(LIVE_RUN, &[&task.0]).await? {
            run::cancel(transaction, RunId(row.get(0))).await?;
        }
        for row in transaction.query(LINKED, &[&task.0]).await? {
            goal_stop(transaction, GoalId(row.get(0)), why).await?;
        }
    }
    if changed {
        steps::save_version(transaction, goal, turn).await?;
        steps::bind_inputs(transaction, goal).await?;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn needs_gpu_vendor_merges_rejects_conflicts_and_round_trips() {
        let amd = Needs {
            gpu_memory: Some(8_000),
            gpu_vendor: Some(GpuVendor::Amd),
            ..Needs::NONE
        };
        let bigger = Needs {
            gpu_memory: Some(16_000),
            ..Needs::NONE
        };
        let merged = amd.with(&bigger).unwrap();
        assert_eq!(merged.gpu_memory, Some(16_000));
        assert_eq!(merged.gpu_vendor, Some(GpuVendor::Amd));
        assert_eq!(bigger.with(&amd).unwrap(), merged);
        assert_eq!(amd.with(&amd).unwrap(), amd);

        let nvidia = Needs {
            gpu_vendor: Some(GpuVendor::Nvidia),
            ..Needs::NONE
        };
        assert_eq!(
            amd.with(&nvidia),
            Err(NeedsConflict::GpuVendor(GpuVendor::Amd, GpuVendor::Nvidia))
        );

        let raw = serde_json::to_value(&amd).unwrap();
        assert_eq!(raw, json!({"gpu_memory": 8000, "gpu_vendor": "amd"}));
        assert_eq!(serde_json::from_value::<Needs>(raw).unwrap(), amd);

        let legacy: Needs = serde_json::from_value(json!({"gpu_memory": 8000})).unwrap();
        assert_eq!(legacy.gpu_vendor, None);
    }

    #[test]
    fn task_needs_no_wake_omits_false_and_round_trips_true() {
        let default_needs = TaskNeeds::default();
        let raw_default = serde_json::to_value(&default_needs).unwrap();
        assert!(raw_default.get("no_wake").is_none(), "{raw_default}");
        assert!(
            !serde_json::from_value::<TaskNeeds>(raw_default)
                .unwrap()
                .no_wake
        );

        let no_wake = TaskNeeds {
            no_wake: true,
            ..TaskNeeds::default()
        };
        let raw_no_wake = serde_json::to_value(&no_wake).unwrap();
        assert_eq!(raw_no_wake["no_wake"], json!(true));
        assert_eq!(
            serde_json::from_value::<TaskNeeds>(raw_no_wake).unwrap(),
            no_wake
        );

        let previous = TaskNeeds {
            work_kit: Some("research".into()),
            work_size: Some("S".into()),
            no_wake: true,
            ..TaskNeeds::default()
        };
        let rejoined = TaskNeeds::default().with_metadata_from(&previous);
        assert!(rejoined.no_wake);
        assert_eq!(rejoined.work_kit.as_deref(), Some("research"));
        assert_eq!(rejoined.work_size.as_deref(), Some("S"));
    }
}
