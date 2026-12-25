//! The one goals record: goals, tasks, runs, and to-dos. Every writer takes the caller's
//! transaction so changes and messages commit atomically, and appends an event with source `goals`.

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

/// Sets a goal's `changed_at`, the reading's `since`, to the start of the transaction, and always past the change an
/// earlier transaction made. The goal driver and others begin their transaction before they wait on events::LOCK, so
/// `now()` can be older than a change that was committed in that wait. A second change in a transaction that did not
/// wait keeps the time, because STUCK_IF_UNCHANGED compares it with the answer that transaction recorded.
macro_rules! changed_at {
    () => {
        changed_at!("now()")
    };
    ($at:literal) => {
        concat!(
            "changed_at = greatest(",
            $at,
            ", changed_at + CASE WHEN changed_at = now() THEN interval '0' ELSE interval '1 microsecond' END)"
        )
    };
}

pub(crate) mod access;
pub mod activity;
mod acts;
pub mod agent_skills;
mod answers;
mod artifact;
pub mod assign;
pub(crate) mod attempts;
mod board;
pub(crate) mod branch;
pub mod browser_profiles;
pub(crate) mod cards;
pub mod check;
pub mod connection;
pub mod contract;
pub mod dated_checks;
pub mod deadline;
pub mod delivery;
pub mod drift;
pub(crate) mod drive;
mod duty;
pub(crate) mod end;
mod evidence;
mod fit;
pub(crate) mod follow_up;
mod forge_issue;
pub mod forge_outside;
mod goal;
mod grounds;
pub(crate) mod guidance;
pub mod handoff;
mod import;
pub mod internal_refs;
pub mod kit;
pub mod ledger;
pub mod lessons;
pub mod node_tools;
mod outward;
mod plan;
pub(crate) mod prepare;
pub mod private_kits;
pub mod progress;
mod proposals;
mod pull_request;
pub(crate) use pull_request::{
    BaseEvidence, CHANGED_TESTS_CHECK, Decision as ForgeDecision, Finding as ForgeFinding, decide,
    format_changed_tests, gate as merge_gate, pending_pull, prepare_merge, pull_request_target,
    still_current,
};
mod read;
pub mod recheck;
pub(crate) mod recorded;
pub mod recovery;
pub(crate) mod requests;
pub mod requeue;
pub mod resume;
mod resume_card;
mod run;
pub mod run_after;
pub mod run_result;
pub mod run_skills;
pub mod runtime;
pub(crate) mod session;
pub mod sizing;
pub mod spend;
mod stall;
pub(crate) mod steps;
mod todo;
pub(crate) mod transfer;
#[cfg(feature = "test-tools")]
pub async fn test_read_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<Option<String>, StoreError> {
    session::read_task(tx, goal, n).await
}
/// Queues a wake of the goal of `conversation` and returns its digest.
#[cfg(feature = "test-tools")]
pub async fn test_admit_wake(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
) -> Result<String, StoreError> {
    session::test_admit_wake(tx, agent, conversation).await
}
#[cfg(feature = "test-tools")]
pub async fn test_transfer_finish(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
) -> Result<(), StoreError> {
    transfer::finish(tx, agent, id).await
}
pub mod verify;
pub mod worker;

pub(crate) use goal::{goal_link, goal_resume_checked};
pub(crate) use read::{listed_items, no_node, stands};
pub(crate) use run::Admission;
pub(crate) use run::wake;

/// One work-record row read together with its `<id>:<xmin>` revision from a single snapshot.
pub(crate) struct WorkRow {
    pub(crate) revision: String,
    pub(crate) date: String,
    pub(crate) grade: String,
    pub(crate) text: String,
}

/// A goal the calling agent finished, and the session it worked in.
pub(crate) struct FinishedGoal {
    pub(crate) id: Uuid,
    pub(crate) conversation: Uuid,
    /// The day it was finished in the time zone asked for.
    pub(crate) day: String,
}

pub(crate) async fn finished_goals(
    tx: &Transaction<'_>,
    timezone: &str,
) -> Result<Vec<FinishedGoal>, StoreError> {
    let rows = tx
        .query(
            "SELECT goal_id, conversation_id, to_char(state_at AT TIME ZONE $1::text, 'YYYY-MM-DD')
             FROM goals.goals WHERE agent = public.lina_current_agent() AND state = 'done'",
            &[&timezone],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| FinishedGoal {
            id: r.get(0),
            conversation: r.get(1),
            day: r.get(2),
        })
        .collect())
}

/// Returns live snapshots (matching `memory.search` columns plus `<id>:<xmin>`) for readable
/// `goal:<uuid>`, `todo:<uuid>`, and `decision:<i64>` refs.
pub(crate) async fn work_snapshots(
    tx: &Transaction<'_>,
    goal_ids: &[Uuid],
    todo_ids: &[Uuid],
    decision_ids: &[i64],
) -> Result<std::collections::HashMap<String, WorkRow>, StoreError> {
    let mut out = std::collections::HashMap::new();
    if !goal_ids.is_empty() {
        for row in tx
            .query(
                "SELECT g.goal_id::text,
                        g.goal_id::text || ':' || g.xmin::text,
                        to_char(g.changed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                        'agent',
                        concat_ws(' ', g.title, g.direction, nullif(g.line, ''))
                 FROM goals.goals AS g WHERE g.goal_id = ANY ($1)",
                &[&goal_ids],
            )
            .await?
        {
            out.insert(
                format!("goal:{}", row.get::<_, String>(0)),
                WorkRow {
                    revision: row.get(1),
                    date: row.get(2),
                    grade: row.get(3),
                    text: row.get(4),
                },
            );
        }
    }
    if !todo_ids.is_empty() {
        for row in tx
            .query(
                "SELECT t.todo_id::text,
                        t.todo_id::text || ':' || t.xmin::text,
                        to_char(t.state_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                        CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
                        concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, ''))
                 FROM goals.todos AS t WHERE t.todo_id = ANY ($1)",
                &[&todo_ids],
            )
            .await?
        {
            out.insert(
                format!("todo:{}", row.get::<_, String>(0)),
                WorkRow {
                    revision: row.get(1),
                    date: row.get(2),
                    grade: row.get(3),
                    text: row.get(4),
                },
            );
        }
    }
    if !decision_ids.is_empty() {
        for row in tx
            .query(
                "SELECT d.decision_id,
                        d.decision_id::text || ':' || d.xmin::text,
                        to_char(d.at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                        CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
                        coalesce(d.sentence, d.data::text)
                 FROM goals.decisions AS d WHERE d.decision_id = ANY ($1)",
                &[&decision_ids],
            )
            .await?
        {
            out.insert(
                format!("decision:{}", row.get::<_, i64>(0)),
                WorkRow {
                    revision: row.get(1),
                    date: row.get(2),
                    grade: row.get(3),
                    text: row.get(4),
                },
            );
        }
    }
    Ok(out)
}

/// Blanks the text of an agent's goals, to-dos and decisions. `memory.search` finds the work records of every agent,
/// and the voice check must not let one situation find another's. The rows stay, since others refer to them; a space
/// stands where the store refuses an empty text.
pub(crate) async fn blank_records(
    owner: &tokio_postgres::Client,
    agent: &AgentId,
) -> Result<(), tokio_postgres::Error> {
    const BLANK: &str = "WITH goal AS (
            UPDATE goals.goals SET title = ' ', direction = '', line = '' WHERE agent = $1
        ), todo AS (
            UPDATE goals.todos SET what = ' ', why = '', line = '', note = NULL, answer = NULL WHERE keeper = $1
        )
        UPDATE goals.decisions SET sentence = ' ', data = NULL WHERE agent = $1";
    owner.execute(BLANK, &[&agent.as_str()]).await?;
    Ok(())
}

use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

pub use crate::wire::worker::ROUND_LIMIT;
pub use crate::world::read::{Agent, Person, agent_served, agents, person};
pub use acts::{
    AGAIN, ActEvidence, ActLookup, Begun, DEFAULT_READ_LIMIT, DEFAULT_READ_WINDOW, NewAct, Outcome,
    OutcomeSource, PriorReceipt, Reported, Seen, Standing, Unknown, WAS_DONE, account_ref,
    act_begin, act_begin_checked, act_end, act_key, act_retry_target, destination_ref,
    prior_receipts,
};
pub(crate) use answers::unread as run_unread;
pub use answers::{AnsweredBy, RunAnswer, answers_file, task_answers};
pub(crate) use artifact::artifacts_committed;
pub use artifact::{
    AREA_REPOS, AfterRow, Artifact, Commit, Touch, area_repos, areas, artifact, artifact_accept,
    artifact_add, artifact_blob_used, artifact_claim_holds, artifact_kept, artifact_lookup,
    artifacts_after, result_keepers,
};
pub use board::{Board, board};
pub use branch::{Moved, branch_hand_back, branch_take_over, run_may_push};
pub use dated_checks::{
    CheckDirection, CheckOrigin, CheckOutcome, DatedCheck, NewDatedCheck, ParsedCheck,
    ReviewResult, dated_check_add, dated_check_goal, dated_check_review, dated_checks_due,
    dated_checks_for_goal, parse_expected, record_from_expected,
};
pub use deadline::{
    Deadline, DeadlineError, DeadlineSpec, EditOrigin, MoveOutcome, Reminder, TaskDue,
};
pub(crate) use drive::shell_script;
pub use drive::{acts_settle, acts_settle_with, go_ahead, show_held};
pub(crate) use duty::carries_check;
pub use duty::{
    Answer as DutyAnswer, CheckSpec, DutyChange, DutyCheck, DutyError, DutyMove, duties,
    duty_agent, duty_move, duty_set, tick as duties_tick,
};
pub use end::{Ended, admit as ends};
pub(crate) use end::{ended_since, told_ending};
pub use evidence::{TodosChecked, todos_check};
pub use forge_issue::{IssueEdit, forge_issue, task_repo};
pub use goal::{
    AreaSet, CatchAll, Closed, Content, Decision, GoalFolder, GoalTitle, Marked, Origin,
    PauseStatus, Renamed, StandaloneShellRun, StandaloneShellRunAttempt, Undone, decision_add,
    decision_add_id, goal_area, goal_area_by_person, goal_area_kept, goal_closed, goal_done,
    goal_done_and_verified, goal_done_by_person, goal_done_rechecked, goal_expect, goal_folders,
    goal_follow, goal_known, goal_open, goal_pause, goal_rename, goal_rename_by_person,
    goal_resume, goal_seen, goal_set_work_plan, goal_stop, goal_stop_at, goal_stop_with_line,
    goal_stop_with_reason, goal_undo_done, goal_wake, item_has_active_run, line_set,
    standalone_shell_run, valid_area,
};
pub(crate) use goal::{goal_playbook, task_recheck, uncovered, unfinished};
pub use handoff::{Handoff, Outward, Proof, ProofKind, proof_missing};
pub use import::{External, ExternalState, todo_import};
pub use internal_refs::{
    FoundRef, RefKind, find_internal_refs, format_refusal, unspoken_internal_refs,
};
pub use ledger::{
    BlockerKind, EndBy, EndComparison, EndGap, EndReason, EvidenceRecorded, FailureOutcome,
    GoalRequest, LedgerEntry, LedgerState, MAX_NO_PROGRESS_FAILURES, NewGoalRequest,
    NewOwnerRequest, OwnedRun, RequestOrigin, RequestStatus,
};
pub(crate) use outward::blocked_send;
pub use outward::{OutwardAct, outward_begin, outward_begin_checked, outward_withdrawn};
pub use plan::{Needs, NewTask, TaskKind, TaskNeeds, plan_change, plan_change_in, tasks_hold};
pub use proposals::open_pending as open_proposal_cards;
pub use pull_request::{
    ChangedTest, Checked, CodeRun, Merge, MergeReady, Merged, Opened, PullRequest,
    PullRequestChangedTest, Review, Reviewer, RunCheck, RunHead, TestChangeKind, code_checking,
    merge_ready, merge_record, pull_request, pull_request_link, pull_request_record,
};
pub use read::{
    Filter, Item, Reading, Stand, Told, decision_belongs, goal_belongs, item, items,
    question_todo_in, stand, todo_belongs, todo_keeper, todo_told, todo_went, todos_raised,
};
pub(crate) use read::{has_running_goal, item_for_board, items_with_contacts, person_answers};
pub use recheck::{
    CloseOutcome, ConfirmedDelivery, DeliveryCheck, DeliveryStatus, Evaluated as RecheckEvaluated,
    ReadResult as DeliveryReadResult, Target as DeliveryTarget, TaskOutcome as DeliveryTaskOutcome,
    close_with as goal_close_with, recheck_with,
};
pub use resume_card::ask as resume_ask;
pub(crate) use resume_card::{answered as resume_answered, declined as resume_declined};
pub(crate) use run::{
    Availability, claim_queued, confirm_exit, held_queued, leave_note, machine_can_take,
    pin_allows_claim, recover_with_contacts, row_kit_pin, run_check_opt, run_round_limit,
    runs_recover_revoked, take_with_contacts,
};
pub use run::{
    Check, Claimed, CleanupOutcome, End, NewRun, Noted, REVIEW_WINDOW, RunNote, StartedBy, Verdict,
    Wait, WithSkills, confirm_exit_at, review_deadline, review_window, run_cancel, run_cancel_at,
    run_cancel_silent, run_check, run_check_at, run_claim, run_claim_without_skills, run_cleanup,
    run_cleanup_at, run_end, run_end_at, run_lost, run_not_handed, run_note, run_notes_hand,
    run_object, run_object_at, run_queue, run_read, run_refused, run_renew, run_take, run_unjoined,
    run_unstarted, run_verdict, run_verdict_at, run_waits, running_runs, runs_recover_quiet,
    runs_running, runs_with_skills, task_needs_set,
};
pub use session::of_goal_for_share;
pub use stall::{STALL, Stall, runs_stall};
pub use steps::{Output, OutputType, PlannedKind, RunWhen, Uses};
pub use todo::{
    Answer, Answered, ApprovalCardMeta, AskedIn, EndedBy, Ending, Held, HoldSet, NewTodo,
    OpenQuestion, OpenedBy, Prepared, QuestionCard, Reopened, Revision, Same, Source,
    approval_card_meta, goal_busy, open_questions, question_answered_before, question_open,
    question_wait, todo_answer, todo_answered_before, todo_approval, todo_ask_again, todo_asked_in,
    todo_assign, todo_close, todo_default, todo_held, todo_hold, todo_line, todo_open,
    todo_prepare, todo_release, todo_reopen, todo_revise, todo_same, todo_show, todo_wait,
    todos_default_due, todos_due, todos_idle, went_ahead,
};
pub(crate) use todo::{
    OpenTitle, approved_mcp, judgement_todos, todo_check_off, todo_defer, todo_lock_reply,
    todos_closed, todos_hidden, todos_titled, tomorrow,
};

macro_rules! id_types {
    ($($name:ident $(($($extra:ident),+))?),* $(,)?) => {
        $(#[derive(Clone, Copy, Debug, PartialEq, Eq $(, $($extra),+)?)] pub struct $name(pub Uuid);)*
    };
}

id_types!(GoalId, TaskId, RunId(Hash), TodoId, DutyId);

/// The token of one claim of a run; only its holder may end the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim(pub Uuid);

str_enum!(enum Kind [Clone, Copy] {
    Goal => "goal",
    Task => "task",
    Run => "run",
    Todo => "todo",
    Act => "act",
    Duty => "duty",
});

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', $1, $2)";
const TOUCH: &str = concat!(
    "UPDATE goals.goals SET ",
    changed_at!(),
    ", wake_tries = 0 WHERE goal_id = $1"
);

pub struct ReportImage<'a> {
    pub media: &'a str,
    pub bytes: &'a [u8],
}

pub struct NewReport<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub body: &'a str,
    pub images: &'a [ReportImage<'a>],
    pub item: Option<Uuid>,
}

pub fn new_report_id() -> String {
    format!("rep_{}", &Uuid::new_v4().simple().to_string()[..12])
}

/// Saves a report, its first version, attached images, event, and outgoing entry.
pub async fn report_save(
    tx: &Transaction<'_>,
    agent: &AgentId,
    session: Uuid,
    report: &NewReport<'_>,
) -> Result<String, StoreError> {
    let id = new_report_id();
    report_save_with_id(tx, agent, session, &id, report).await
}

/// Saves a report under a caller-reserved ID (used when delivery is held behind a pre-send check).
pub async fn report_save_with_id(
    tx: &Transaction<'_>,
    agent: &AgentId,
    session: Uuid,
    id: &str,
    report: &NewReport<'_>,
) -> Result<String, StoreError> {
    const REPORT: &str = "INSERT INTO goals.reports (report_id, agent_id, title, summary, goal) VALUES ($1, $2, $3, $4, $5)";
    const VERSION: &str = "INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body, session_id) VALUES ($1, 1, $2, $3, $4, $5, $6)";
    const CREATED: &str =
        "INSERT INTO public.events (source, kind, id) VALUES ('reports', 'created', $1)";

    lock(tx).await?;
    let id = id.to_owned();
    let (a, conv, item) = (
        agent.as_str(),
        session.to_string(),
        report.item.map(|i| i.to_string()),
    );
    exec(
        tx,
        REPORT,
        &[&id, &a, &report.title, &report.summary, &item],
    )
    .await?;
    exec(
        tx,
        VERSION,
        &[&id, &a, &report.title, &report.summary, &report.body, &conv],
    )
    .await?;
    for (position, image) in (0_i32..).zip(report.images) {
        report_image_add(tx, &id, agent, position, image.media, image.bytes).await?;
    }
    exec(tx, CREATED, &[&id]).await?;
    let once_key = format!("report:{id}");
    let out = crate::outgoing::record(
        tx,
        crate::outgoing::NewOutgoing {
            agent: a,
            kind: crate::outgoing::Kind::Report,
            purpose: Some(crate::outgoing::Purpose::Answer),
            item_kind: Some("report"),
            item_id: Some(&id),
            title: report.title,
            body: report.summary,
            attention: None,
            due_at: None,
            deliver_after: None,
            once_key: Some(&once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run: false,
        },
        crate::outgoing::now_utc(),
        "UTC",
    )
    .await;
    if let Err(crate::outgoing::OutgoingError::Store(err)) = out {
        return Err(err);
    }
    Ok(id)
}

async fn report_image_add(
    tx: &Transaction<'_>,
    report: &str,
    agent: &AgentId,
    position: i32,
    media: &str,
    bytes: &[u8],
) -> Result<(), StoreError> {
    const IMAGE: &str = "INSERT INTO goals.report_images (report_id, version, position, agent_id, media, bytes) VALUES ($1, 1, $2, $3, $4, $5)";
    exec(
        tx,
        IMAGE,
        &[&report, &position, &agent.as_str(), &media, &bytes],
    )
    .await
}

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
    // Include every queue transition that emits a run event, even when a
    // different writer displaces an assignment. PostgreSQL signals on commit.
    if matches!(kind, Kind::Run) {
        tx.execute(
            "SELECT pg_notify('lina_run_queued', '') FROM goals.runs
             WHERE run_id=$1 AND state='queued'",
            &[&id],
        )
        .await?;
    }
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

/// Reads the standing of many goals or their steps. On a connection that stays open while the store grows, PostgreSQL can
/// go on planning the statements inside the step functions (`goals.step_blocks`) again at each call, so this read reuses
/// their plans. The setting ends with the read. A later statement that asks the step functions about many goals plans
/// them itself, so it goes through here too.
pub(crate) async fn query_standing(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
) -> Result<Vec<Row>, StoreError> {
    tx.batch_execute("SET LOCAL plan_cache_mode = force_generic_plan")
        .await?;
    let rows = tx.query(sql, params).await?;
    tx.batch_execute("SET LOCAL plan_cache_mode TO DEFAULT")
        .await?;
    Ok(rows)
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

/// Test seam rendering a worker brief and worker payload without touching `talk`.
#[cfg(feature = "test-tools")]
pub fn test_render_worker(base_brief: &str, skills: &[String]) -> (String, String, String) {
    let worker_brief = drive::brief(base_brief, skills);
    let kit = kit::Kit {
        skills: run_skills::Skills {
            version: String::new(),
            skills: Vec::new(),
        },
        agents: Vec::new(),
        prompt: String::new(),
    };
    let payload = worker::Worker::new(worker_brief.clone(), kit);
    (worker_brief, payload.system_prompt, payload.brief)
}
