//! The one work record: goals, tasks, runs, to-dos, machines, and routines. Every writer takes the caller's
//! transaction so changes and messages commit atomically, and appends an event with source `work`.

macro_rules! str_enum {
    ($vis:vis enum $name:ident $([$($der:ident),+])? { $($var:ident => $s:literal),+ $(,)? }) => {
        $(#[derive($($der),+)])?
        $vis enum $name { $($var),+ }
        impl $name {
            $vis fn as_str(self) -> &'static str {
                match self { $(Self::$var => $s),+ }
            }
        }
    };
}

mod artifact;
mod goal;
mod machine;
mod notice;
mod plan;
mod push;
mod read;
mod routine;
mod run;
pub mod secrets;
mod settings;
mod settings_check;
mod todo;

pub(crate) use goal::goal_link;
pub(crate) use notice::notice_reference;
pub(crate) use read::no_machine;

use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use self::secrets::SecretsError;
use crate::events;
use crate::store::{StoreError, Transaction};

pub use artifact::{
    AREA_REPOS, AfterRow, Artifact, Commit, Touch, area_repos, areas, artifact, artifact_accept,
    artifact_add, artifact_blob_used, artifact_claim_holds, artifact_kept, artifact_lookup,
    artifacts_after,
};
pub use goal::{
    AreaSet, Content, Decision, GoalFolder, Marked, Origin, Renamed, decision_add, goal_area,
    goal_area_by_person, goal_done, goal_done_by_person, goal_folders, goal_open, goal_rename,
    goal_rename_by_person, goal_resume, goal_stop, goal_wake, line_set, valid_area,
};
pub use machine::{
    Ask, Asked, Facts, FailingTool, Failure, FailureKind, Gpu, Grant, Os, Pairing, Permissions,
    machine_ask, machine_ask_end, machine_by_token, machine_invite, machine_join, machine_remove,
    machine_seen, machine_tools, pairing_by_token, pairing_redeem, pairing_remove, pairing_start,
    pairings,
};
pub use notice::{
    Notice, NoticeOwed, NoticeRead, Reference, notice_add, notice_read, notice_say, notices_owed,
    notices_read_through,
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
    Check, Claimed, End, Lapsed, NewRun, Noted, StartedBy, Verdict, WithSkills, run_cancel_silent,
    run_check, run_claim, run_claim_without_skills, run_end, run_lost, run_note, run_notes_hand,
    run_queue, run_renew, run_start, run_take, run_unjoined, run_unstarted, run_verdict, run_waits,
    runs_lapsed, runs_with_skills, task_needs_set,
};
pub use settings::{
    SettingsEdit, SettingsRevision, SettingsWrite, settings_history, settings_revision,
    settings_write,
};
pub use todo::{
    Answer, Answered, EndedBy, Held, NewTodo, OpenedBy, Reopened, Revision, Same, Source,
    goal_busy, todo_answer, todo_approval, todo_ask_again, todo_close, todo_held, todo_line,
    todo_open, todo_release, todo_reopen, todo_revise, todo_same, todo_show, todos_due, todos_idle,
};

macro_rules! id_types {
    ($($name:ident $(($($extra:ident),+))?),* $(,)?) => {
        $(#[derive(Clone, Copy, Debug, PartialEq, Eq $(, $($extra),+)?)] pub struct $name(pub Uuid);)*
    };
}

id_types!(
    GoalId,
    TaskId,
    RunId(Hash),
    TodoId,
    MachineId,
    PairingId,
    RoutineId,
    NoticeId
);

/// The token of one claim of a run; only its holder may end the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim(pub Uuid);

str_enum!(enum Kind [Clone, Copy] {
    Goal => "goal",
    Task => "task",
    Run => "run",
    Todo => "todo",
    Machine => "machine",
    Routine => "routine",
    Notice => "notice",
    Pairing => "pairing",
});

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('work', $1, $2)";
const TOUCH: &str = "UPDATE goals.goals SET changed_at = now(), wake_tries = 0 WHERE goal_id = $1";
const CONN_PUT: &str = "INSERT INTO permissions.connections (vault, title, read_at, error)
    SELECT DISTINCT $1::text, title, now(), $3::text FROM unnest($2::text[]) AS title
    ON CONFLICT (vault, title) DO UPDATE SET read_at = excluded.read_at, error = excluded.error
    WHERE permissions.connections.read_at <= excluded.read_at";
const SECRET_USE_ADD: &str = "INSERT INTO permissions.secret_uses
        (agent, action, title, item, field, vault, shared_with, run_id, conversation_id, call_id)
    SELECT coalesce(
        (SELECT g.agent FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
         WHERE r.run_id = $7),
        (SELECT c.agent_id FROM talk.tool_calls c WHERE c.conversation_id = $8 AND c.call_id = $9)),
        $1, $2, $3, $4, $5, $6, $7, $8, $9";

/// Writers queue here before any row write so they never deadlock on lock order and `seq` order is commit order.
async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    exec(tx, events::LOCK, &[]).await
}

async fn event(tx: &Transaction<'_>, kind: Kind, id: Uuid) -> Result<(), StoreError> {
    exec(tx, EVENT, &[&kind.as_str(), &id.to_string()]).await
}

/// Marks a goal changed (`changed_at` is the reading's `since`, and a change resets `wake_tries`).
async fn touch(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    exec(tx, TOUCH, &[&goal.0]).await
}

async fn emit(
    tx: &Transaction<'_>,
    kind: Kind,
    id: Uuid,
    goal: Option<Uuid>,
) -> Result<(), StoreError> {
    event(tx, kind, id).await?;
    if let Some(goal) = goal {
        touch(tx, GoalId(goal)).await?;
    }
    Ok(())
}

async fn exec(tx: &Transaction<'_>, sql: &str, params: Params<'_>) -> Result<(), StoreError> {
    tx.execute(sql, params).await?;
    Ok(())
}

async fn exec_hit(tx: &Transaction<'_>, sql: &str, params: Params<'_>) -> Result<bool, StoreError> {
    Ok(tx.execute(sql, params).await? > 0)
}

async fn exists(tx: &Transaction<'_>, sql: &str, params: Params<'_>) -> Result<bool, StoreError> {
    Ok(tx.query_opt(sql, params).await?.is_some())
}

async fn query_col<T: for<'a> FromSql<'a>>(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
) -> Result<T, StoreError> {
    Ok(tx.query_one(sql, params).await?.get(0))
}

async fn query_opt_col<T: for<'a> FromSql<'a>>(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
) -> Result<Option<T>, StoreError> {
    Ok(tx.query_opt(sql, params).await?.map(|r| r.get(0)))
}

async fn query_map<T>(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
    f: impl FnMut(&Row) -> T,
) -> Result<Vec<T>, StoreError> {
    Ok(tx.query(sql, params).await?.iter().map(f).collect())
}

async fn lock_exec_event(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
    kind: Kind,
    id: Uuid,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if !exec_hit(tx, sql, params).await? {
        return Ok(false);
    }
    event(tx, kind, id).await?;
    Ok(true)
}

/// Records one vault read of `titles`; item-specific failures mark only that item.
pub async fn connection_read(
    transaction: &Transaction<'_>,
    vault: &str,
    titles: &[&str],
    outcome: Result<(), &SecretsError>,
) -> Result<(), StoreError> {
    let (named, error) = match outcome {
        Ok(()) => (None, None),
        Err(error) => (error.names_item(), Some(error.to_string())),
    };
    let titles: Vec<&str> = named.map_or_else(|| titles.to_vec(), |t| vec![t]);
    exec(transaction, CONN_PUT, &[&vault, &titles, &error]).await
}

#[derive(Clone, Copy, Debug)]
pub enum SecretAction<'a> {
    Use(&'a str),
    Add(&'a str),
    Change(&'a str),
    Archive,
    Delete,
    Share(&'a [String]),
}

#[derive(Clone, Copy, Debug)]
pub enum SecretBy<'a> {
    Run(RunId),
    Call { conversation: Uuid, call: &'a str },
}

#[derive(Clone, Copy, Debug)]
pub struct SecretUse<'a> {
    pub action: SecretAction<'a>,
    pub title: &'a str,
    pub item: &'a str,
    pub vault: &'a str,
    pub by: SecretBy<'a>,
}

/// Records one secret use/write without storing values; unknown run or call errors so no value leaks unrecorded.
pub async fn secret_use(
    transaction: &Transaction<'_>,
    row: SecretUse<'_>,
) -> Result<(), StoreError> {
    let (action, field, shared_with) = match row.action {
        SecretAction::Use(f) => ("use", Some(f), None),
        SecretAction::Add(f) => ("add", Some(f), None),
        SecretAction::Change(f) => ("change", Some(f), None),
        SecretAction::Archive => ("archive", None, None),
        SecretAction::Delete => ("delete", None, None),
        SecretAction::Share(addrs) => ("share", None, Some(addrs)),
    };
    let (run, conversation, call) = match row.by {
        SecretBy::Run(run) => (Some(run.0), None, None),
        SecretBy::Call { conversation, call } => (None, Some(conversation), Some(call)),
    };
    exec(
        transaction,
        SECRET_USE_ADD,
        &[
            &action,
            &row.title,
            &row.item,
            &field,
            &row.vault,
            &shared_with,
            &run,
            &conversation,
            &call,
        ],
    )
    .await
}
