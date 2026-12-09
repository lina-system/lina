//! The one work record (build 3 design on lina#1306): goals, their tasks and runs, to-dos, machines, and routines with
//! their fires. These functions are its only writer. Each takes the caller's transaction, so a caller composes several
//! changes and a message in one commit, and the store wakes the events sockets after it. Each change
//! leaves one state for another with one guarded statement; from the wrong state it changes nothing and returns false
//! or None, never an error. Each row it inserts or moves appends one event with source `work` in the same transaction.

mod artifact;
mod connection;
mod decision;
mod goal;
mod line;
mod machine;
mod note;
mod notice;
mod pairing;
mod plan;
mod push;
mod read;
mod routine;
mod run;
mod secret_use;
pub mod secrets;
mod settings;
mod settings_check;
mod todo;

pub(crate) use read::no_machine;

use uuid::Uuid;

use crate::events;
use crate::store::{StoreError, Transaction};

pub use artifact::{
    AREA_REPOS, AfterRow, Artifact, Commit, Touch, area_repos, areas, artifact, artifact_accept,
    artifact_add, artifact_blob_used, artifact_claim_holds, artifact_kept, artifact_lookup,
    artifacts_after,
};
pub use connection::connection_read;
pub use decision::{Content, Decision, Origin, decision_add};
pub(crate) use goal::goal_link;
pub use goal::{
    AreaSet, GoalFolder, Marked, Renamed, goal_area, goal_area_by_person, goal_done,
    goal_done_by_person, goal_folders, goal_open, goal_rename, goal_rename_by_person, goal_resume,
    goal_stop, goal_wake, valid_area,
};
pub use line::line_set;
pub use machine::{
    Ask, Asked, Facts, FailingTool, Failure, FailureKind, Gpu, Grant, Os, Permissions, machine_ask,
    machine_ask_end, machine_by_token, machine_invite, machine_join, machine_remove, machine_seen,
    machine_tools,
};
pub use note::{Noted, run_note, run_notes_hand};
pub(crate) use notice::notice_reference;
pub use notice::{
    Notice, NoticeOwed, NoticeRead, Reference, notice_add, notice_read, notice_say, notices_owed,
    notices_read_through,
};
pub use pairing::{
    Pairing, pairing_by_token, pairing_redeem, pairing_remove, pairing_start, pairings,
};
pub use plan::{Needs, NewTask, TaskKind, TaskNeeds, plan_change};
pub use push::{
    Owed, Subscription, push_gone, push_owed, push_shown, push_subscribe, push_unsubscribe,
};
pub use read::{
    Agent, Filter, Item, Machine, Person, Reading, Stand, Told, agent_served, agents, item, items,
    machines, person, stand, todo_keeper, todo_told, todos_raised,
};
pub use routine::{
    Automation, Due, Fire, Fired, Job, JobDue, Move, RoutineChange, automation, automations,
    job_fire, jobs_due, routine_fire, routine_move, routine_run, routine_set, routines_due,
};
pub use run::{
    Check, Claimed, End, Lapsed, NewRun, StartedBy, Verdict, WithSkills, run_cancel_silent,
    run_check, run_claim, run_claim_without_skills, run_end, run_lost, run_queue, run_renew,
    run_start, run_take, run_unjoined, run_unstarted, run_verdict, run_waits, runs_lapsed,
    runs_with_skills, task_needs_set,
};
pub use secret_use::{SecretAction, SecretBy, SecretUse, secret_use};
pub use settings::{
    SettingsEdit, SettingsRevision, SettingsWrite, settings_history, settings_revision,
    settings_write,
};
pub use todo::{
    Answer, Answered, EndedBy, Held, NewTodo, OpenedBy, Reopened, Revision, Same, Source,
    goal_busy, todo_answer, todo_approval, todo_ask_again, todo_close, todo_held, todo_line,
    todo_open, todo_release, todo_reopen, todo_revise, todo_same, todo_show, todos_due, todos_idle,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TodoId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MachineId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairingId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutineId(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeId(pub Uuid);

/// The token of one claim of a run; only its holder may end the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim(pub Uuid);

/// The `kind` of a work event: the table of the row that changed.
#[derive(Clone, Copy)]
enum Kind {
    Goal,
    Task,
    Run,
    Todo,
    Machine,
    Routine,
    Notice,
    Pairing,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Goal => "goal",
            Kind::Task => "task",
            Kind::Run => "run",
            Kind::Todo => "todo",
            Kind::Machine => "machine",
            Kind::Routine => "routine",
            Kind::Notice => "notice",
            Kind::Pairing => "pairing",
        }
    }
}

const EVENT: &str = "INSERT INTO memory.events (source, kind, id) VALUES ('work', $1, $2)";

const TOUCH: &str = "UPDATE work.goals SET changed_at = now(), wake_tries = 0 WHERE goal_id = $1";

/// The first statement of every change. Writers queue here before any row write, so they never deadlock on lock
/// order, `seq` order is commit order, and counters such as the next task `n` are read after the last writer committed.
async fn lock(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute(events::LOCK, &[]).await?;
    Ok(())
}

async fn event(transaction: &Transaction<'_>, kind: Kind, id: Uuid) -> Result<(), StoreError> {
    transaction
        .execute(EVENT, &[&kind.as_str(), &id.to_string()])
        .await?;
    Ok(())
}

/// Marks a goal changed by a change to one of its tasks, runs or to-dos: `changed_at` is the `since` of its reading, and
/// a change ends a run of wakes that changed nothing.
async fn touch(transaction: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    transaction.execute(TOUCH, &[&goal.0]).await?;
    Ok(())
}
