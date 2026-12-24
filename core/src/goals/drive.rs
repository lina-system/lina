//! Goal driver rules (lina#1306): reads rows, applies an ordered rule table to open/stopped goals,
//! and admits session turns and post-commit sentence requests (`phrase`, `tell`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::json;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::events;
use crate::goals::end;
use crate::goals::private_kits::RunKitPin;
use crate::goals::run::{
    Admission, LIMIT_WAIT_TOTAL, past_limit_total, queue_attempt_with_kit, row_kit_pin,
};
use crate::goals::session::{self, Goal};
use crate::goals::verify;
use crate::goals::{
    self, ActLookup, GoalId, NewRun, NewTodo, OpenedBy, Reading, RunId, Seen, StartedBy, TaskId,
    TodoId, Unknown, acts, run_result,
};
use crate::memory::briefing::Briefing;
use crate::model;
use crate::permissions::ask::todo::Key;
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::goals::{self as talk, Opener, Said, Turn};
use crate::world::{self, others::Other};

/// True when every non-dropped task of the goal is a `shell` task that opted out of agent wake-ups.
macro_rules! no_wake_shell {
    ($goal:literal) => {
        concat!(
            "(EXISTS (SELECT 1 FROM goals.tasks t WHERE t.goal_id = ",
            $goal,
            " AND t.state <> 'dropped') AND NOT EXISTS (SELECT 1 FROM goals.tasks t WHERE t.goal_id = ",
            $goal,
            " AND t.state <> 'dropped' AND (t.tool IS DISTINCT FROM 'shell' OR t.needs -> 'no_wake' IS DISTINCT FROM 'true'::jsonb)))"
        )
    };
}
pub(super) use no_wake_shell;

const NO_WAKE_SHELL: &str = concat!("SELECT ", no_wake_shell!("$1"));
const NO_WAKE_SETTLE: &str = "SELECT
        EXISTS (
            SELECT 1 FROM goals.runs r JOIN goals.tasks t USING (task_id)
            WHERE t.goal_id = $1 AND r.state IN ('queued', 'running', 'checking')
        ) AS active,
        (
            EXISTS (SELECT 1 FROM goals.tasks t WHERE t.goal_id = $1 AND t.state <> 'dropped')
            AND NOT EXISTS (
                SELECT 1 FROM goals.tasks t
                WHERE t.goal_id = $1 AND t.state <> 'dropped'
                  AND (
                      t.state <> 'done'
                      OR NOT EXISTS (
                          SELECT 1 FROM goals.runs r
                          WHERE r.task_id = t.task_id AND r.state = 'proven'
                      )
                  )
            )
            AND NOT EXISTS (
                SELECT 1 FROM goals.runs r JOIN goals.tasks t USING (task_id)
                WHERE t.goal_id = $1
                  AND r.state NOT IN ('proven', 'accepted', 'rejected', 'cancelled')
            )
        ) AS all_proven,
        (
            SELECT r.state FROM goals.tasks t
            JOIN LATERAL (
                SELECT state FROM goals.runs
                WHERE task_id = t.task_id
                ORDER BY attempt DESC LIMIT 1
            ) r ON true
            WHERE t.goal_id = $1 AND t.state = 'planned'
              AND r.state IN ('unverified', 'rejected', 'cancelled')
            ORDER BY t.n LIMIT 1
        ) AS failed_state,
        (
            SELECT nullif(r.line, '') FROM goals.runs r JOIN goals.tasks t USING (task_id)
            WHERE t.goal_id = $1 AND r.state = 'proven'
            ORDER BY r.state_at DESC, r.attempt DESC LIMIT 1
        ) AS proven_line";

/// How often parked open goals are re-verified in one set-based query to catch lost event ranges.
const RECONCILE_EVERY: Duration = Duration::from_secs(30);
const MAX_EVENT_SEQ: &str = "SELECT coalesce(max(seq), 0)::bigint FROM public.events";
const GOALS: &str = "SELECT goal_id, agent, conversation_id, title, state, task_id FROM goals.goals
    WHERE (state = 'open' AND NOT (goal_id = ANY($2))) OR (state = 'stopped' AND goal_id = ANY($1)) ORDER BY created_at, goal_id";
const CHANGED: &str = "WITH changes AS (
        SELECT kind, id::uuid AS id FROM public.events WHERE seq > $1 AND seq <= $2
        AND source = 'goals' AND kind IN ('goal','task','run','act','todo'))
    SELECT id FROM changes WHERE kind = 'goal'
    UNION SELECT t.goal_id FROM changes c JOIN goals.tasks t ON t.task_id = c.id WHERE c.kind = 'task'
    UNION SELECT g.goal_id FROM changes c JOIN goals.goals g ON g.task_id = c.id WHERE c.kind = 'task'
    UNION SELECT g.goal_id FROM changes c JOIN goals.tasks t ON c.id = ANY(t.held_by)
        JOIN goals.goals g USING (task_id) WHERE c.kind = 'todo'
    UNION SELECT t.goal_id FROM changes c JOIN goals.runs r ON r.run_id = c.id
        JOIN goals.tasks t USING (task_id) WHERE c.kind = 'run'
    UNION SELECT t.goal_id FROM changes c JOIN goals.acts a ON a.act_id = c.id
        JOIN goals.tasks t USING (task_id) WHERE c.kind = 'act'
    UNION SELECT w.goal_id FROM changes c JOIN goals.todos w ON w.todo_id = c.id
        WHERE c.kind = 'todo' AND w.goal_id IS NOT NULL
    UNION SELECT t.goal_id FROM changes c JOIN goals.todos w ON w.todo_id = c.id
        JOIN goals.tasks t ON t.task_id = w.task_id WHERE c.kind = 'todo' AND w.task_id IS NOT NULL";
const SPOKEN: &str =
    "SELECT DISTINCT id FROM public.events WHERE source = 'talk' AND seq > $1 AND seq <= $2";
const QUESTIONS_ON_START: &str = "SELECT DISTINCT goal_id FROM goals.todos
    WHERE goal_id IS NOT NULL AND state IN ('open', 'done')";
/// Set-based eligibility check and state fingerprint shared by parking a single goal and periodic reconciliation.
const GOAL_STAMPS: &str = "WITH todos AS (
        SELECT coalesce(w.goal_id, t.goal_id) AS gid,
               bool_or(w.goal_id IS NOT NULL AND w.state = 'open' AND NOT goals.went_ahead(w.todo_id)) AS has_open_wait,
               jsonb_agg(jsonb_build_array(
                   w.todo_id, w.state, w.ended_by, w.answer_source,
                   extract(epoch FROM w.state_at)::text, w.task_id, w.goal_id, goals.went_ahead(w.todo_id)
               ) ORDER BY w.todo_id) AS sig
        FROM goals.todos w
        LEFT JOIN goals.tasks t ON w.goal_id IS NULL AND t.task_id = w.task_id
        WHERE w.goal_id = ANY($1) OR (w.goal_id IS NULL AND t.goal_id = ANY($1))
        GROUP BY coalesce(w.goal_id, t.goal_id)
    ), tasks AS (
        SELECT t.goal_id AS gid,
               jsonb_agg(jsonb_build_array(
                   t.task_id, t.state, extract(epoch FROM t.state_at)::text, t.doer,
                   t.branch_holder, t.after, t.held_by, t.tool, t.needs, l.goal_id, l.state
               ) ORDER BY t.task_id, l.goal_id NULLS FIRST) AS sig
        FROM goals.tasks t
        LEFT JOIN goals.goals l ON l.task_id = t.task_id
        WHERE t.goal_id = ANY($1)
        GROUP BY t.goal_id
    ), runs AS (
        SELECT t.goal_id AS gid,
               bool_or(r.state IN ('queued', 'running', 'checking', 'unverified')) AS has_live_run,
               jsonb_agg(jsonb_build_array(
                   r.run_id, r.state, extract(epoch FROM r.state_at)::text,
                   r.verified_by, r.cause, r.attempt, r.started_by
               ) ORDER BY r.run_id) AS sig
        FROM goals.runs r
        JOIN goals.tasks t USING (task_id)
        WHERE t.goal_id = ANY($1)
        GROUP BY t.goal_id
    ), decisions AS (
        SELECT d.goal_id AS gid,
               jsonb_agg(jsonb_build_array(
                   d.decision_id, d.origin, d.todo_id,
                   d.data #>> '{secret_grounds,verdict}', d.data->>'kind', extract(epoch FROM d.at)::text
               ) ORDER BY d.decision_id) AS sig
        FROM goals.decisions d
        WHERE d.goal_id = ANY($1)
        GROUP BY d.goal_id
    )
    SELECT g.goal_id,
           (g.state = 'open'
            AND g.limit_reason IS NULL
            AND NOT coalesce(g.limit_until > now(), false)
            AND coalesce(td.has_open_wait, false)
            AND NOT coalesce(rn.has_live_run, false)) AS eligible,
           md5(jsonb_build_array(
               g.state,
               extract(epoch FROM g.state_at)::text,
               extract(epoch FROM g.changed_at)::text,
               g.wakes,
               g.wake_tries,
               g.limit_reason,
               extract(epoch FROM g.limit_until)::text,
               extract(epoch FROM g.limit_waited)::text,
               g.final_turn,
               g.task_id,
               g.title,
               g.line,
               CASE WHEN pt.task_id IS NOT NULL THEN jsonb_build_array(pt.state, pt.held_by) END,
               td.sig,
               tk.sig,
               rn.sig,
               dc.sig
           )::text) AS stamp
    FROM goals.goals g
    LEFT JOIN goals.tasks pt ON pt.task_id = g.task_id
    LEFT JOIN todos td ON td.gid = g.goal_id
    LEFT JOIN tasks tk ON tk.gid = g.goal_id
    LEFT JOIN runs rn ON rn.gid = g.goal_id
    LEFT JOIN decisions dc ON dc.gid = g.goal_id
    WHERE g.goal_id = ANY($1)";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Parked {
    agent: AgentId,
    conversation: Uuid,
    turns: talk::TurnStamp,
    stamp: String,
}

#[derive(Default)]
pub(crate) struct Cursor {
    pub(crate) through: Option<i64>,
    pub(super) retry: HashSet<Uuid>,
    pending: HashMap<String, HashSet<Uuid>>,
    parked: HashMap<Uuid, Parked>,
    reconciled_at: Option<Instant>,
}

impl Cursor {
    pub(super) fn wait_for_turn(&mut self, agent: &AgentId, id: Uuid) {
        self.pending
            .entry(agent.as_str().to_owned())
            .or_default()
            .insert(id);
    }

    async fn changed(
        &self,
        tx: &Transaction<'_>,
        through: i64,
        resync: bool,
        next: &mut Cursor,
    ) -> Result<Vec<Uuid>, StoreError> {
        let mut ids: Vec<_> = self.retry.iter().copied().collect();
        let reconcile = !resync
            && self
                .reconciled_at
                .is_some_and(|at| at.elapsed() >= RECONCILE_EVERY);
        let agents = if !resync && let Some(after) = self.through {
            if after == through {
                if reconcile {
                    next.reconciled_at = Some(Instant::now());
                    reconcile_parked(tx, &mut ids, next).await?;
                }
                return Ok(ids);
            }
            ids.extend(
                tx.query(CHANGED, &[&after, &through])
                    .await?
                    .iter()
                    .map(|r| r.get::<_, Uuid>(0)),
            );
            tx.query(SPOKEN, &[&after, &through])
                .await?
                .iter()
                .map(|row| AgentId::new(row.get::<_, String>(0)))
                .collect()
        } else {
            next.parked.clear();
            next.reconciled_at = Some(Instant::now());
            // Restart recovery reads open request-ledger items first so their linked goals resume ahead of others.
            for item in crate::goals::ledger::open_items_for_recovery(tx, None).await? {
                for goal_id in item.goal_ids {
                    if !ids.contains(&goal_id) {
                        ids.push(goal_id);
                    }
                }
            }
            for row in tx.query(QUESTIONS_ON_START, &[]).await? {
                let goal_id: Uuid = row.get(0);
                if !ids.contains(&goal_id) {
                    ids.push(goal_id);
                }
            }
            crate::world::agent::with_model(tx).await?
        };
        let include_failed = resync || self.through.is_none();
        for agent in agents {
            if let Some(pending) = next.pending.remove(agent.as_str()) {
                ids.extend(pending);
            }
            let convs: Vec<(Uuid, talk::TurnStamp, Uuid)> = next
                .parked
                .iter()
                .filter(|(_, p)| p.agent == agent)
                .map(|(goal_id, p)| (p.conversation, p.turns, *goal_id))
                .collect();
            let seen: Vec<(Uuid, talk::TurnStamp)> =
                convs.iter().map(|(c, t, _)| (*c, *t)).collect();
            let (refs, moved) = store::within(tx, &agent, async || {
                let refs = talk::pending_owner_references(tx, include_failed).await?;
                let moved = talk::changed_conversations(tx, &seen).await?;
                Ok((refs, moved))
            })
            .await?;
            ids.extend(refs);
            if !moved.is_empty() {
                let moved: HashSet<Uuid> = moved.into_iter().collect();
                for (conv, _, goal_id) in convs {
                    if moved.contains(&conv) {
                        ids.push(goal_id);
                    }
                }
            }
        }
        if reconcile {
            next.reconciled_at = Some(Instant::now());
            reconcile_parked(tx, &mut ids, next).await?;
        }
        Ok(ids)
    }
}

async fn reconcile_parked(
    tx: &Transaction<'_>,
    ids: &mut Vec<Uuid>,
    next: &mut Cursor,
) -> Result<(), StoreError> {
    for id in ids.iter() {
        next.parked.remove(id);
    }
    if next.parked.is_empty() {
        return Ok(());
    }
    let parked_ids: Vec<Uuid> = next.parked.keys().copied().collect();
    let seen: HashMap<Uuid, (bool, String)> = tx
        .query(GOAL_STAMPS, &[&parked_ids])
        .await?
        .into_iter()
        .map(|row| (row.get(0), (row.get(1), row.get(2))))
        .collect();
    let mut by_agent: HashMap<String, Vec<(Uuid, talk::TurnStamp, Uuid)>> = HashMap::new();
    let mut drifted = Vec::new();
    for (goal_id, parked) in &next.parked {
        match seen.get(goal_id) {
            Some((true, stamp)) if *stamp == parked.stamp => {
                by_agent
                    .entry(parked.agent.as_str().to_owned())
                    .or_default()
                    .push((parked.conversation, parked.turns, *goal_id));
            }
            _ => drifted.push(*goal_id),
        }
    }
    for goal_id in drifted {
        next.parked.remove(&goal_id);
        ids.push(goal_id);
    }
    for (agent, convs) in by_agent {
        let agent = AgentId::new(agent);
        let seen: Vec<(Uuid, talk::TurnStamp)> = convs.iter().map(|(c, t, _)| (*c, *t)).collect();
        let (refs, moved) = store::within(tx, &agent, async || {
            let refs = talk::pending_owner_references(tx, true).await?;
            let moved = talk::changed_conversations(tx, &seen).await?;
            Ok((refs, moved))
        })
        .await?;
        for id in refs {
            next.parked.remove(&id);
            ids.push(id);
        }
        if !moved.is_empty() {
            let moved: HashSet<Uuid> = moved.into_iter().collect();
            for (conv, _, goal_id) in convs {
                if moved.contains(&conv) {
                    next.parked.remove(&goal_id);
                    ids.push(goal_id);
                }
            }
        }
    }
    Ok(())
}

async fn park_if_eligible(
    tx: &Transaction<'_>,
    goal: &Goal,
    turns: talk::TurnStamp,
) -> Result<Driven, StoreError> {
    let ids = [goal.id.0];
    let Some(row) = tx.query_opt(GOAL_STAMPS, &[&ids.as_slice()]).await? else {
        return Ok(Driven::None);
    };
    if !row.get::<_, bool>(1) {
        return Ok(Driven::None);
    }
    Ok(Driven::Parked(Parked {
        agent: goal.agent.clone(),
        conversation: goal.conversation,
        turns,
        stamp: row.get(2),
    }))
}
const GOAL_STATE: &str = "SELECT state, wakes, title, limit_reason, final_turn, line, state_at,
        coalesce(limit_until > now(), false) AS limited,
        limit_waited > make_interval(secs => $3) AND wake_tries >= $4 AS spent
    FROM goals.goals
    WHERE goal_id = $1 AND agent = public.lina_current_agent() AND conversation_id = $2";
const LIMIT_LIFTED: &str = "UPDATE goals.goals SET limit_until = NULL WHERE goal_id = $1";
const WAKE_TURN: &str = "UPDATE goals.goals SET wake_turn = $2 WHERE goal_id = $1";
const FINAL: &str = "UPDATE goals.goals SET limit_reason = $2, final_turn = $3 WHERE goal_id = $1";

/// The session of a task's goal, when the task waits on to-dos (lina#572).
const HELD_IN: &str =
    "SELECT g.conversation_id, g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.held_by <> '{}'";
const TASK_HELD: &str = "SELECT h.state, h.ended_by, h.answer_source, h.state_at,
        ARRAY(SELECT d.message_id FROM goals.decisions d
              WHERE d.todo_id = h.todo_id AND d.at = h.state_at AND d.message_id IS NOT NULL)
    FROM goals.tasks t JOIN goals.todos h ON h.todo_id = ANY(t.held_by)
    WHERE t.task_id = $1";
const RUNS: &str = "SELECT count(*) FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id) WHERE g.goal_id = $1 AND r.state_at >= g.state_at";
/// A queued run that the plan or lost access holds back takes no place, or three of them would keep the goal's
/// independent steps from starting.
static LIVE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT count(*) FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1
        AND (r.state = 'running' OR r.state = 'queued' AND NOT EXISTS (SELECT FROM goals.run_blocks(t.task_id))
            AND NOT EXISTS (SELECT FROM {} AND s.task_id = t.task_id))",
        super::access::held()
    )
});

/// Planned tasks whose last run was core-rejected (non-`lost`) within follow-up/attempt caps and with no open to-do.
pub(crate) const FOLLOW_UPS: &str = "SELECT t.task_id, t.brief, t.tool, r.cause, r.result, r.brief, r.run_id, r.state_at,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.tasks t JOIN LATERAL (SELECT * FROM goals.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r ON true
    WHERE t.goal_id = $1 AND t.state = 'planned' AND r.state = 'rejected' AND r.verified_by = 'core' AND r.cause <> 'lost'
      AND (SELECT count(*) FROM goals.runs f WHERE f.task_id = t.task_id AND f.state = 'rejected' AND f.verified_by = 'core' AND f.cause <> 'lost'
             AND f.attempt >= (SELECT coalesce(max(o.attempt), 0) FROM goals.runs o WHERE o.task_id = t.task_id AND o.started_by <> 'rule')) <= $2
      AND (SELECT count(*) FROM goals.runs a WHERE a.task_id = t.task_id AND a.cause <> 'lost') < $3
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id)) ORDER BY t.n";

static READY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT t.task_id, t.brief, t.tool FROM goals.tasks t
        WHERE t.goal_id = $1 AND t.state = 'planned' AND goals.step_ready(t.task_id)
          AND NOT EXISTS (SELECT FROM {} AND s.task_id = t.task_id) ORDER BY t.n",
        super::access::held()
    )
});

/// Planned tasks whose run was lost and whose next run was held: for the person's words on its vault items
/// (crate::goals::grounds), on a to-do in its `held_by` the person reopened or was still answering (its
/// replacement was refused), or on a step it comes after that changed since (crate::goals::steps). The lost run is `cancelled` when the node went quiet, and `rejected` with cause `lost`
/// when the node kept polling (`run_take`). Queued again as the lost run would have been, once queue_attempt admits it.
const HELD_AGAIN: &str = "SELECT t.task_id, t.brief, coalesce(r.tool, t.tool), r.brief,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.tasks t JOIN LATERAL (SELECT * FROM goals.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r ON true
    WHERE t.goal_id = $1 AND t.state = 'planned' AND t.doer IS NULL AND t.branch_holder = 'run' AND r.cause = 'lost'
      AND r.state IN ('cancelled', 'rejected')
      AND (EXISTS (SELECT FROM goals.decisions d WHERE d.goal_id = t.goal_id
              AND d.at >= r.state_at AND d.data #>> '{secret_grounds,task}' = t.n::text
              AND d.data #>> '{secret_grounds,verdict}' = 'held')
        OR t.held_by <> '{}'
        OR EXISTS (SELECT FROM unnest(t.after) AS a (n)
            CROSS JOIN LATERAL goals.step_lineage(goals.step_current(t.goal_id, a.n)) l
            JOIN goals.tasks d ON d.task_id = l.task_id LEFT JOIN goals.acts x ON x.task_id = d.task_id
            WHERE greatest(d.state_at, x.state_at) >= r.state_at))
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id)) ORDER BY t.n";

const ANSWERED: &str = "SELECT w.state_at, w.ended_by, w.answer_source,
        ARRAY(SELECT d.message_id FROM goals.decisions d
              WHERE d.todo_id = w.todo_id AND d.at = w.state_at AND d.message_id IS NOT NULL)
    FROM goals.todos w
    WHERE w.goal_id = $1 AND w.state = 'done'
    ORDER BY w.state_at DESC";

const STUCK_IF_UNCHANGED: &str = "UPDATE goals.goals SET wake_tries = $2::bigint
    WHERE goal_id = $1 AND wake_tries < $2::bigint AND changed_at <= $3";

const SKILLS: &str = "SELECT skills, needs, kind FROM goals.tasks t WHERE task_id = $1
    AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state IN ('queued','running','checking','unverified'))";

/// A task was held for its vault items after the session's last turn that could review it began
/// (crate::goals::grounds).
const HELD: &str = "SELECT EXISTS (SELECT FROM goals.decisions d WHERE d.goal_id = $1
        AND d.data #>> '{secret_grounds,verdict}' = 'held' AND d.at > coalesce($2::timestamptz, '-infinity'))";

const SAID: &str = "the person said something about this goal";
const HELD_WAKE: &str = "a task waits before it runs: no words of the person on this goal name a vault item it uses, \
    their latest words that name it say not to use it, or the item was archived or deleted since, and its decision says which. Ask the person; once they name the item, record \
    it with plan decided by person, and the task starts by itself";
const STALLED_WAKE: &str = "a run of this goal, or a part of one, stopped writing activity";
const ANSWER: &str = "a to-do of this goal, which is stopped, was answered";
const ANSWERED_OPEN: &str = "a to-do of this goal was answered";

pub(crate) struct Say {
    pub todo: TodoId,
    pub agent: AgentId,
    pub title: String,
    pub state: &'static str,
    pub cause: String,
    pub recommend: &'static str,
}

#[derive(Default)]
enum Driven {
    Turn(Turn),
    Say(Say),
    Pending,
    /// A stopped goal whose session waits for a model limit: no event says the reset came, so each pass looks again.
    Limited,
    /// An open goal proven to wait solely on an open decision with reliable event wakes.
    Parked(Parked),
    #[default]
    None,
}

pub(crate) struct Limits {
    pub live: i64,
    pub attempts: i64,
    pub follow_ups: i64,
    pub runs: i64,
    pub wakes: i32,
    pub tries: i64,
}

pub(crate) const LIMITS: Limits = Limits {
    live: 3,
    attempts: 3,
    follow_ups: 1,
    runs: 40,
    wakes: 60,
    tries: 3,
};

pub(crate) struct Rejected<'a> {
    pub run: RunId,
    pub at: SystemTime,
    pub by_core: bool,
    pub cause: &'a str,
    pub result: Option<&'a str>,
}

/// The heading the person's answers had in a brief written before they moved to the claim (lina#573). A run queued
/// before the upgrade still holds one, and its follow-up starts from the base before it.
const BRIEF_ANSWERS: &str = "\n\nThe person's answers:\n";
const BRIEF_SKILLS: &str = "\n\nSkills: ";
const BRIEF_REJECTED: &str = "\n\nThe last run was rejected: ";
const BRIEF_MARKERS: [&str; 3] = [BRIEF_ANSWERS, BRIEF_SKILLS, BRIEF_REJECTED];

pub(crate) fn or_report(res: Result<(), StoreError>) {
    if let Err(e) = res {
        store::report(&e);
    }
}

pub(crate) async fn shared_or<T: Default>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> T {
    store.shared(work).await.unwrap_or_else(|e| {
        store::report(&e);
        T::default()
    })
}

pub(crate) async fn scoped_or<T: Default>(
    store: &Store,
    agent: &AgentId,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> T {
    store.scoped(agent, work).await.unwrap_or_else(|e| {
        store::report(&e);
        T::default()
    })
}

pub(crate) async fn scoped_ok(
    store: &Store,
    agent: &AgentId,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<(), StoreError>,
) {
    or_report(store.scoped(agent, work).await);
}

/// The brief of a new run: the session's words and the task's skills. The person's answers are not in it: the claim
/// gives them in a field of their own (crate::goals::answers, lina#573).
pub(super) fn brief(base: &str, skills: &[String]) -> String {
    let mut brief = base.to_owned();
    if !skills.is_empty() {
        let _ = write!(brief, "{BRIEF_SKILLS}{}", skills.join(", "));
    }
    brief
}

/// The shell script of a `shell` run: strips only core-appended answer, skill, or rejection prose
/// that follows `task_brief`, preserving any prose-like text inside the script itself.
pub(crate) fn shell_script<'a>(task_brief: &'a str, run_brief: &'a str) -> &'a str {
    if let Some(rest) = run_brief.strip_prefix(task_brief)
        && (rest.is_empty() || BRIEF_MARKERS.iter().any(|m| rest.starts_with(m)))
    {
        return task_brief;
    }
    run_brief
}

fn follow_base<'a>(task_brief: &'a str, run_brief: &'a str) -> &'a str {
    if let Some(rest) = run_brief.strip_prefix(task_brief)
        && (rest.is_empty()
            || rest.starts_with(BRIEF_ANSWERS)
            || rest.starts_with(BRIEF_SKILLS)
            || rest.starts_with(BRIEF_REJECTED))
    {
        return task_brief;
    }
    BRIEF_MARKERS
        .into_iter()
        .filter_map(|m| run_brief.find(m))
        .min()
        .map_or(run_brief, |at| &run_brief[..at])
}

pub(crate) async fn live(tx: &Transaction<'_>, goal: GoalId) -> Result<i64, StoreError> {
    Ok(tx.query_one(&*LIVE, &[&goal.0]).await?.get(0))
}

/// The person's time zone from their LINA agent (read under its RLS scope), or UTC.
pub(crate) async fn person_zone(store: &Store) -> Result<String, StoreError> {
    let person = store.shared(async |tx| goals::person(tx).await).await?;
    let Some(lina) = person.lina_agent.map(AgentId::new) else {
        return Ok("UTC".to_owned());
    };
    store
        .scoped(&lina, async |tx| {
            Ok(world::read::timezone(tx, &lina)
                .await?
                .unwrap_or_else(|| "UTC".to_owned()))
        })
        .await
}

/// [`person_zone`] inside an existing transaction of any scope.
pub(crate) async fn person_zone_in_tx(tx: &Transaction<'_>) -> Result<String, StoreError> {
    let zone = match goals::person(tx).await?.lina_agent {
        Some(lina) => crate::world::agent::timezone(tx, &lina).await?,
        None => None,
    };
    Ok(zone.unwrap_or_else(|| "UTC".to_owned()))
}

/// Best-effort timezone lookup inside an existing transaction: person's LINA agent, then `keeper`, falling back to UTC.
/// The rows this scope can read come first; a shared transaction reads none and asks for the zone by name.
pub(crate) async fn zone_in_tx(
    tx: &Transaction<'_>,
    keeper: &AgentId,
) -> Result<String, StoreError> {
    let person = goals::person(tx).await?;
    if let Some(lina) = person.lina_agent.as_deref().map(AgentId::new)
        && let Some(zone) = world::read::timezone(tx, &lina).await?
    {
        return Ok(zone);
    }
    if let Some(zone) = world::read::timezone(tx, keeper).await? {
        return Ok(zone);
    }
    if person.lina_agent.is_some() {
        return person_zone_in_tx(tx).await;
    }
    let zone = crate::world::agent::timezone(tx, keeper.as_str()).await?;
    Ok(zone.unwrap_or_else(|| "UTC".to_owned()))
}

/// Ends each question whose wait for the person is over with its recommendation (lina#112), and gives the turns that
/// go on with it. Each is ended once: a question already ended, also before a restart, is not open any more.
pub async fn go_ahead(store: &Store, now: DateTime<Utc>) -> Vec<Turn> {
    let mut turns = Vec::new();
    for todo in shared_or(store, async |tx| goals::todos_default_due(tx, now).await).await {
        // In its keeper's scope, as the keeper's own turns are: the core's own reads see no agent's row.
        let Some(keeper) = shared_or(store, async |tx| goals::todo_keeper(tx, todo).await).await
        else {
            continue;
        };
        let went = scoped_or(store, &keeper, async |tx| {
            lock_quotes(tx).await?;
            match goals::todo_default(tx, todo, goals::Ending::Due(now)).await? {
                Some(goal) => went_on(tx, todo, goal).await,
                None => Ok(None),
            }
        });
        turns.extend(went.await);
    }
    turns
}

/// The turn that goes on with a question's recommendation: in the conversation that asked it, or in its goal's session
/// while the goal is open. A stopped goal is not resumed by silence.
async fn went_on(
    tx: &Transaction<'_>,
    todo: TodoId,
    goal: Option<GoalId>,
) -> Result<Option<Turn>, StoreError> {
    let Some(told) = goals::todo_went(tx, todo).await? else {
        return Ok(None);
    };
    let words = format!(
        "Nobody answered \"{}\" in time, so it goes ahead with your recommendation: {}. Act on it. An answer the \
         person gives later corrects it.",
        told.what, told.answer
    );
    let key = told.once_key.as_deref().and_then(Key::parse);
    if let Some(goal) = goal
        && !matches!(key, Some(Key::Question { .. }))
    {
        return tell_goal(tx, goal, &words).await;
    }
    let Some(row) = talk::agent(tx, &told.keeper).await? else {
        return Ok(None);
    };
    let native = Some(json!({"answers": todo.0}));
    if let Some(Key::Question { conversation, .. }) = key {
        let turn = talk::queue(
            tx,
            &told.keeper,
            &row,
            conversation,
            Uuid::new_v4(),
            Said::Core(Opener::Note, &words),
            native,
        );
        return Ok(Some(turn.await?));
    }
    let chat = talk::app_conversation(tx, &told.keeper, &row).await?;
    Ok(Some(
        talk::queue(
            tx,
            &told.keeper,
            &row,
            chat,
            Uuid::new_v4(),
            Said::Core(Opener::Note, &words),
            native,
        )
        .await?,
    ))
}

/// The turn that tells the session of `goal`, which works on the recommendation of `todo`, that the person put the
/// question on hold or lifted the hold (lina#607).
pub(crate) async fn hold_told(
    tx: &Transaction<'_>,
    todo: TodoId,
    goal: GoalId,
    hold: bool,
) -> Result<Option<Turn>, StoreError> {
    let Some(told) = goals::todo_went(tx, todo).await? else {
        return Ok(None);
    };
    let words = if hold {
        format!(
            "The person put \"{}\" on hold. Stop going on with your recommendation: start nothing that depends on it \
             until they answer or lift the hold. Go on with the rest.",
            told.what
        )
    } else {
        format!(
            "The person lifted the hold on \"{}\" without an answer, so it goes ahead with your recommendation again. \
             An answer they give later corrects it.",
            told.what
        )
    };
    tell_goal(tx, goal, &words).await
}

/// The turn that tells the session of `goal` why it is woken, while the goal is open. It is a turn of the goal's present
/// agent, so it is written in that agent's scope: the goal may have changed hands since a question's keeper asked.
async fn tell_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
    words: &str,
) -> Result<Option<Turn>, StoreError> {
    let Some(goal) = session::of_goal(tx, goal)
        .await?
        .filter(|g| g.state == "open")
    else {
        return Ok(None);
    };
    store::within(tx, &goal.agent, async || {
        let Some(row) = talk::agent(tx, &goal.agent).await? else {
            return Ok(None);
        };
        Ok(Some(session::admit_wake(tx, &goal, &row, words).await?))
    })
    .await
}

async fn enter_due_checks(store: &Store, now: DateTime<Utc>) -> Vec<Turn> {
    let zone = person_zone(store).await.unwrap_or_else(|e| {
        store::report(&e);
        "UTC".to_owned()
    });
    let start_hour = shared_or(store, async |tx| crate::settings::day_start_hour(tx).await).await;
    let today = crate::day::person_day_in(now, &zone, start_hour);
    super::dated_checks::dated_checks_due(store, today).await
}

pub async fn show_held(store: &Store, at: DateTime<Utc>) {
    // Idle ones go first so none takes a place under the day's ceiling.
    for (todo, keeper) in shared_or(store, async |tx| goals::todos_idle(tx).await).await {
        show(store, &keeper, todo, None).await;
    }
    or_report(
        async {
            let zone = person_zone(store).await?;
            for (todo, keeper) in store
                .shared(async |tx| goals::todos_due(tx, at, &zone).await)
                .await?
            {
                show(store, &keeper, todo, Some((at, &zone))).await;
            }
            Ok(())
        }
        .await,
    );
}

async fn show(store: &Store, keeper: &AgentId, todo: TodoId, set: Option<(DateTime<Utc>, &str)>) {
    scoped_ok(store, keeper, async |tx| {
        let row = talk::agent(tx, keeper).await?;
        let shown = match set {
            Some((at, zone)) => goals::todo_show(tx, todo, at, zone).await?,
            None => goals::todo_release(tx, todo).await?,
        };
        if shown && let Some(row) = row {
            let chat = talk::app_conversation(tx, keeper, &row).await?;
            talk::point_card(tx, chat, todo.0, None).await?;
        }
        Ok(())
    })
    .await;
}

enum Settlement {
    Legacy(Seen),
    Structured(acts::ReadClaim, ActLookup),
}

/// Settles the outward acts whose outcome is unknown (lina#165). Each is read once with `read`, outside every
/// transaction, and proof either way sets its row. One the reading leaves unknown stays so and no run does it again:
/// on the approval floor, or when a planned step waits on it, it opens one to-do for the person, and otherwise the person
/// is asked nothing.
pub async fn acts_settle(store: &Store, read: impl AsyncFn(&Unknown) -> Seen) {
    for act in shared_or(store, async |tx| acts::unsettled(tx).await).await {
        let lookup = if act.read_due {
            Some(Settlement::Legacy(read(&act.unknown).await))
        } else {
            None
        };
        settle_one(store, &act, lookup).await;
    }
}

/// Like [`acts_settle`], supporting structured receiver evidence and transient read retries within persisted limits
/// (`read_limit`, `read_deadline`, `next_read_at`). Each due read slot is reserved atomically before calling `read`, so
/// overlapping passes cannot exceed `read_limit` or overwrite a newer schedule. A transient error keeps `read_at` NULL
/// and asks nobody until the retry allowance or deadline is exhausted; a restart preserves the remaining allowance.
pub async fn acts_settle_with(store: &Store, read: impl AsyncFn(&Unknown) -> ActLookup) {
    for act in shared_or(store, async |tx| acts::unsettled(tx).await).await {
        let lookup = if act.read_due {
            let claim = match store
                .shared(async |tx| acts::claim_read(tx, &act).await)
                .await
            {
                Ok(Some(claim)) => claim,
                Ok(None) => continue,
                Err(error) => {
                    store::report(&error);
                    continue;
                }
            };
            Some(Settlement::Structured(claim, read(&act.unknown).await))
        } else {
            None
        };
        settle_one(store, &act, lookup).await;
    }
}

async fn settle_one(store: &Store, act: &acts::Unsettled, lookup: Option<Settlement>) {
    if let Some(lookup) = lookup {
        let result = store
            .shared(async |tx| match lookup {
                Settlement::Legacy(seen) => acts::decide(tx, act, seen).await,
                Settlement::Structured(claim, lookup) => {
                    acts::decide_lookup(tx, act, claim, lookup).await
                }
            })
            .await;
        match result {
            Ok(acts::Decided::StillUnknown) => {}
            Ok(acts::Decided::Settled | acts::Decided::Waiting) => return,
            Err(error) => {
                store::report(&error);
                return;
            }
        }
    } else if act.read_exhausted {
        match store.shared(async |tx| acts::exhaust(tx, act).await).await {
            Ok(acts::Decided::StillUnknown) => {}
            Ok(acts::Decided::Settled | acts::Decided::Waiting) => return,
            Err(error) => {
                store::report(&error);
                return;
            }
        }
    }
    if act.asks {
        scoped_ok(store, &act.agent, async |tx| {
            let Some(row) = talk::agent(tx, &act.agent).await? else {
                return Ok(());
            };
            if let Some(todo) = acts::ask(tx, act).await? {
                let chat = talk::app_conversation(tx, &act.agent, &row).await?;
                talk::point_card(tx, chat, todo.0, None).await?;
            }
            Ok(())
        })
        .await;
    }
}

pub(crate) async fn pass(
    services: &Services,
    cursor: &mut Cursor,
    last: i64,
) -> (Vec<Turn>, Vec<Say>) {
    let store = &services.store;
    verify::drive(store, &services.home, services.forge.as_deref()).await;
    // The core reads no pull request or comment yet: its forge client speaks git alone (lina#165).
    acts_settle(store, async |_| Seen::Unavailable).await;
    let now = SystemTime::now().into();
    let mut went = go_ahead(store, now).await;
    show_held(store, now).await;
    went.extend(enter_due_checks(store, now).await);
    super::proposals::open_pending_logged(store).await;
    let selected = store
        .shared(async |tx| {
            let max_seq: i64 = tx.query_one(MAX_EVENT_SEQ, &[]).await?.get(0);
            let resync = cursor.through.is_some_and(|after| max_seq < after) || max_seq < last;
            let through = max_seq;
            let mut next = Cursor {
                through: Some(through),
                pending: cursor.pending.clone(),
                parked: cursor.parked.clone(),
                reconciled_at: cursor.reconciled_at,
                ..Cursor::default()
            };
            let changed = cursor.changed(tx, through, resync, &mut next).await?;
            for id in &changed {
                next.parked.remove(id);
            }
            let skip: Vec<Uuid> = next.parked.keys().copied().collect();
            let (mut goals, mut priority) = (Vec::new(), Vec::new());
            if resync || cursor.through.is_none() {
                for item in crate::goals::ledger::open_items_for_recovery(tx, None).await? {
                    for gid in item.goal_ids {
                        if !priority.contains(&gid) {
                            priority.push(gid);
                        }
                    }
                }
            }
            for r in tx.query(GOALS, &[&changed, &skip]).await? {
                // A goal opened for a task handed to its agent waits while that task waits (lina#572).
                if let Some(task) = r.get::<_, Option<Uuid>>(5)
                    && let Some(parent) = held_by_agent(tx, TaskId(task)).await?
                {
                    next.parked.remove(&r.get::<_, Uuid>(0));
                    if r.get::<_, &str>(4) == "stopped" {
                        next.wait_for_turn(&parent, r.get(0));
                    }
                    continue;
                }
                goals.push(session::from_row(&r));
            }
            if !priority.is_empty() {
                goals.sort_by_key(|g| {
                    priority
                        .iter()
                        .position(|id| *id == g.id.0)
                        .unwrap_or(usize::MAX)
                });
            }
            Ok((goals, changed, resync, next))
        })
        .await;
    let (mut turns, mut says) = (went, Vec::new());
    let (goals, changed, resync, mut next) = match selected {
        Ok(selection) => selection,
        Err(e) => {
            store::report(&e);
            return (turns, says);
        }
    };
    for goal in &goals {
        match store
            .scoped(&goal.agent, async |tx| {
                drive(tx, goal, &services.home).await
            })
            .await
        {
            Ok(Driven::Turn(t)) => {
                next.parked.remove(&goal.id.0);
                if goal.state == "stopped" {
                    next.wait_for_turn(&goal.agent, goal.id.0);
                }
                turns.push(t);
            }
            Ok(Driven::Say(s)) => {
                next.parked.remove(&goal.id.0);
                says.push(s);
            }
            Ok(Driven::Pending) => {
                next.parked.remove(&goal.id.0);
                next.wait_for_turn(&goal.agent, goal.id.0);
            }
            Ok(Driven::Limited) => {
                next.parked.remove(&goal.id.0);
                next.retry.insert(goal.id.0);
            }
            Ok(Driven::Parked(parked)) => {
                next.parked.insert(goal.id.0, parked);
            }
            Ok(Driven::None) => {
                next.parked.remove(&goal.id.0);
            }
            Err(e) => {
                next.parked.remove(&goal.id.0);
                store::report(&e);
                next.retry.insert(goal.id.0);
            }
        }
    }
    let targets = if resync {
        None
    } else {
        cursor.through.map(|_| changed.as_slice())
    };
    let ended = end::selected(store, services.forge.is_some(), targets, &mut next).await;
    if let Some(ended) = ended {
        *cursor = next;
        if !ended.is_empty() {
            services.refine.notify_one();
        }
        turns.extend(ended);
    }
    (turns, says)
}

/// Taken before the events' lock by a transaction that may wake a goal: a wake marks the messages it quotes, and a forget
/// holds this lock and such a message when it asks for the events' lock.
pub(crate) async fn lock_quotes(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))",
        &[],
    )
    .await?;
    Ok(())
}

async fn drive(tx: &Transaction<'_>, goal: &Goal, home: &Path) -> Result<Driven, StoreError> {
    lock_quotes(tx).await?;
    // Take events::LOCK before any read so concurrent core rejections/resumes cannot race this pass.
    tx.execute(events::LOCK, &[]).await?;
    let Some(row) = talk::agent(tx, &goal.agent).await? else {
        return Ok(Driven::None);
    };
    let total = LIMIT_WAIT_TOTAL.as_secs_f64();
    let tries = i32::try_from(LIMITS.tries).expect("the tries of a goal are few");
    let Some(goal_row) = tx
        .query_opt(
            GOAL_STATE,
            &[&goal.id.0, &goal.conversation, &total, &tries],
        )
        .await?
    else {
        return Ok(Driven::None);
    };
    let (state, wakes): (String, i32) = (goal_row.get(0), goal_row.get(1));
    if !matches!(state.as_str(), "open" | "stopped") {
        return Ok(Driven::None);
    }
    let goal = &Goal {
        id: goal.id,
        agent: goal.agent.clone(),
        conversation: goal.conversation,
        title: goal_row.get(2),
        state,
    };
    let turns = talk::turn_times(tx, goal.conversation).await?;
    let (pending, last_turn) = (turns.pending, turns.last_turn);
    if pending && goal.state == "stopped" {
        return Ok(Driven::Pending);
    }
    let last_limited = talk::last_limited(tx, goal.conversation).await?;
    let limited =
        goal_row.get("limited") && limit_holds(tx, goal, &row, last_limited.as_ref()).await?;
    let spent: bool = goal_row.get("spent");
    // A stop during the wait also stops what the limited turn was woken for. Only what the person says later wakes it.
    let since = last_limited
        .filter(|(_, began)| goal.state == "stopped" && Some(*began) == last_turn)
        .map(|_| goal_row.get::<_, SystemTime>("state_at"));
    if limited && goal.state == "stopped" {
        return Ok(Driven::Limited);
    }
    // Once any session turn exists (owner correction or to-do answer), the goal is no longer
    // model-free and must stay under its goal session instead of auto-settling.
    let no_wake_shell = !pending
        && last_turn.is_none()
        && tx
            .query_one(NO_WAKE_SHELL, &[&goal.id.0])
            .await?
            .get::<_, bool>(0);
    let mut slots = 0;
    if goal.state == "open" {
        let runs: i64 = tx.query_one(RUNS, &[&goal.id.0]).await?.get(0);
        let reason = match goal_row.get::<_, Option<&str>>(3) {
            Some(reason) => Some(reason),
            None if runs >= LIMITS.runs => Some("runs"),
            None if wakes >= LIMITS.wakes => Some("wakes"),
            None => None,
        };
        if let Some(reason) = reason {
            if pending || limited {
                return Ok(Driven::None);
            }
            if no_wake_shell || goal_row.get::<_, Option<Uuid>>(4).is_some() {
                goals::goal_stop(tx, goal.id, reason).await?;
                return Ok(Driven::None);
            }
            let mut why = format!(
                "The goal reached its {reason} limit. Write the final record now. State what you finished, what remains and where to find the results. Do not start work or ask to continue."
            );
            let progress: &str = goal_row.get("line");
            if !progress.is_empty() {
                why.push_str("\nLast progress: ");
                why.push_str(progress);
            }
            let turn = session::admit_wake(tx, goal, &row, &why).await?;
            tx.execute(FINAL, &[&goal.id.0, &reason, &turn.id]).await?;
            return Ok(Driven::Turn(turn));
        }
        slots = LIMITS.runs - runs;
    }
    let ledger_blocked = goal.state == "open"
        && super::ledger::blocked_reason_for_goal(tx, goal.id)
            .await?
            .is_some();
    if !pending && !limited {
        let wake = if session::untold(tx, goal, spent, since).await? {
            Some(SAID)
        } else if spent {
            None
        } else if let Some(answered) = answer_wake(tx, goal, &turns, since).await? {
            Some(answered)
        } else if ledger_blocked {
            None
        } else if !no_wake_shell
            && goal.state == "open"
            && tx
                .query_one(
                    HELD,
                    &[
                        &goal.id.0,
                        &talk::last_past_limits(tx, goal.conversation).await?,
                    ],
                )
                .await?
                .get::<_, bool>(0)
        {
            Some(HELD_WAKE)
        } else {
            None
        };
        if let Some(why) = wake {
            return Ok(Driven::Turn(
                session::admit_wake(tx, goal, &row, why).await?,
            ));
        }
        if ledger_blocked {
            return Ok(Driven::None);
        }
        if !no_wake_shell
            && !spent
            && goal.state == "open"
            && !session::untold_stalls(tx, goal).await?.is_empty()
        {
            return Ok(Driven::Turn(
                session::admit_wake(tx, goal, &row, STALLED_WAKE).await?,
            ));
        }
    }
    if goal.state != "open" || ledger_blocked {
        return Ok(Driven::None);
    }
    super::grounds::refresh(tx, goal.id).await?;
    let mut live = live(tx, goal.id).await?;
    let ceiling = LIMITS.live.min(live + slots);
    let mut had_task_work = false;
    for r in tx
        .query(
            FOLLOW_UPS,
            &[&goal.id.0, &LIMITS.follow_ups, &LIMITS.attempts],
        )
        .await?
    {
        had_task_work = true;
        if live >= ceiling {
            break;
        }
        let rej = Rejected {
            run: RunId(r.get(6)),
            at: r.get(7),
            by_core: true,
            cause: r.get(3),
            result: r.get(4),
        };
        let base = if r.get::<_, Option<&str>>(2) == Some(goals::node_tools::SHELL) {
            shell_script(r.get(1), r.get(5))
        } else {
            follow_base(r.get(1), r.get(5))
        };
        let carried_kit = row_kit_pin(&r);
        live += i64::from(
            queue(
                tx,
                goal,
                &r,
                base,
                Retry {
                    started_by: StartedBy::Rule,
                    rejected: Some(rej),
                    kit: Some(&carried_kit),
                },
                home,
            )
            .await?,
        );
    }
    for r in tx.query(HELD_AGAIN, &[&goal.id.0]).await? {
        had_task_work = true;
        if live >= ceiling {
            break;
        }
        let base = if r.get::<_, Option<&str>>(2) == Some(goals::node_tools::SHELL) {
            shell_script(r.get(1), r.get(3))
        } else {
            follow_base(r.get(1), r.get(3))
        };
        let carried_kit = row_kit_pin(&r);
        live += i64::from(
            queue(
                tx,
                goal,
                &r,
                base,
                Retry {
                    started_by: StartedBy::Rule,
                    rejected: None,
                    kit: Some(&carried_kit),
                },
                home,
            )
            .await?,
        );
    }
    for r in tx.query(&*READY, &[&goal.id.0]).await? {
        had_task_work = true;
        if live >= ceiling {
            break;
        }
        live += i64::from(
            queue(
                tx,
                goal,
                &r,
                r.get(1),
                Retry {
                    started_by: StartedBy::Plan,
                    rejected: None,
                    kit: None,
                },
                home,
            )
            .await?,
        );
    }
    if no_wake_shell {
        if live == 0 && !super::access::waits_for_person(tx, goal.id).await? {
            settle_no_wake_shell(tx, goal.id).await?;
        }
        return Ok(Driven::None);
    }
    let stand = goals::stand(tx, goal.id)
        .await?
        .ok_or(StoreError::MissingGoalReading(goal.id.0))?;
    if matches!(stand.reading, Reading::Running | Reading::Stuck)
        && super::access::waits_for_person(tx, goal.id).await?
    {
        return Ok(Driven::None);
    }
    match stand.reading {
        Reading::Running if !pending && goals::goal_wake(tx, goal.id).await? => {
            let mut detail = stand.detail;
            let waiting = super::access::waiting(tx, &[goal.id.0]).await?;
            waiting.tell(goal.id.0, &mut detail);
            let turn = session::admit_wake(tx, goal, &row, &detail.join("; ")).await?;
            tx.execute(WAKE_TURN, &[&goal.id.0, &turn.id]).await?;
            Ok(Driven::Turn(turn))
        }
        // Third wake reads stuck while running; only its end settles it, and the to-do stops further wakes.
        Reading::Stuck if !pending => Ok(stuck(tx, goal, &row, spent)
            .await?
            .map_or(Driven::None, Driven::Say)),
        Reading::Waiting if !pending && !limited && !had_task_work && live == 0 => {
            park_if_eligible(tx, goal, turns.stamp).await
        }
        _ => Ok(Driven::None),
    }
}

/// Settles a standalone `no_wake` shell goal once no run is queued, running, or checking:
/// marks it `done` only when every non-dropped task is `done` with a `proven` run, and stops it
/// when a planned task ended `unverified`, `rejected` (retries exhausted), or `cancelled`.
async fn settle_no_wake_shell(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    let row = tx.query_one(NO_WAKE_SETTLE, &[&goal.0]).await?;
    if row.get::<_, bool>("active") {
        return Ok(());
    }
    if row.get::<_, bool>("all_proven") {
        let line: Option<String> = row.get("proven_line");
        goals::goal_done(tx, goal, line.as_deref(), &[], &[]).await?;
        return Ok(());
    }
    if let Some(reason) = row.get::<_, Option<String>>("failed_state") {
        goals::goal_stop(tx, goal, &reason).await?;
    }
    Ok(())
}

/// Whether the task waits on the to-dos in its `held_by` (lina#572). Every run is queued through
/// crate::goals::run::queue_attempt, which asks this first, so no path starts a held task.
pub(crate) async fn task_held(tx: &Transaction<'_>, task: TaskId) -> Result<bool, StoreError> {
    Ok(held_by_agent(tx, task).await?.is_some())
}

async fn held_by_agent(tx: &Transaction<'_>, task: TaskId) -> Result<Option<AgentId>, StoreError> {
    let Some(goal) = tx.query_opt(HELD_IN, &[&task.0]).await? else {
        return Ok(None);
    };
    let conversation: Uuid = goal.get(0);
    let agent = AgentId::new(goal.get::<_, &str>(1));
    let held: bool = store::within(tx, &agent, async || {
        let turns = talk::turn_times(tx, conversation).await?;
        for row in tx.query(TASK_HELD, &[&task.0]).await? {
            let state: &str = row.get(0);
            if state == "open" {
                return Ok(true);
            }
            let ended_by: Option<&str> = row.get(1);
            let answer_source: Option<&str> = row.get(2);
            let state_at: SystemTime = row.get(3);
            let msg_ids: Vec<i64> = row.get(4);
            let after_complete = turns.last_complete.is_none_or(|b| state_at > b);
            let after_ended = turns.last_ended.is_none_or(|b| state_at > b);
            let waiting = (ended_by == Some("person") && after_complete)
                || (ended_by == Some("agent") && answer_source != Some("this_turn") && after_ended)
                || (ended_by == Some("agent")
                    && answer_source == Some("this_turn")
                    && after_complete
                    && !talk::any_message_turn_complete(tx, conversation, &msg_ids).await?);
            if waiting {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await?;
    Ok(held.then_some(agent))
}

/// Whether the known limit that ended the session's last limited turn still stands in the way of a wake. It is that
/// model's limit: a wake on another model does not wait for it.
async fn limit_holds(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    last: Option<&(String, SystemTime)>,
) -> Result<bool, StoreError> {
    let choice = crate::settings::goal_model(tx).await?;
    let model = choice
        .as_ref()
        .map_or(row.get("model"), |c| c.model.as_str());
    if last.is_some_and(|(limited, _)| limited == model) {
        return Ok(true);
    }
    goals::lock_exec_event(
        tx,
        LIMIT_LIFTED,
        &[&goal.id.0],
        goals::Kind::Goal,
        goal.id.0,
    )
    .await?;
    Ok(false)
}

async fn answer_wake(
    tx: &Transaction<'_>,
    goal: &Goal,
    turns: &talk::TurnTimes,
    since: Option<SystemTime>,
) -> Result<Option<&'static str>, StoreError> {
    let mut matched = None;
    for row in tx.query(ANSWERED, &[&goal.id.0]).await? {
        let state_at: SystemTime = row.get(0);
        let ended_by: Option<&str> = row.get(1);
        let answer_source: Option<&str> = row.get(2);
        let msg_ids: Vec<i64> = row.get(3);
        let after_complete = turns.last_complete.is_none_or(|b| state_at > b);
        let after_ended = turns.last_ended.is_none_or(|b| state_at > b);
        let hit = (ended_by == Some("person") && after_complete)
            || (ended_by == Some("agent") && answer_source != Some("this_turn") && after_ended)
            || (ended_by == Some("agent")
                && answer_source == Some("this_turn")
                && after_complete
                && !talk::any_message_turn_complete(tx, goal.conversation, &msg_ids).await?);
        if hit {
            matched = Some(state_at);
            break;
        }
    }
    let Some(at) = matched else {
        return Ok(None);
    };
    if since.is_some_and(|stopped| at < stopped) {
        return Ok(None);
    }
    if talk::failed_tries_since(tx, goal.conversation, at).await? < LIMITS.tries {
        return Ok(Some(if goal.state == "open" {
            ANSWERED_OPEN
        } else {
            ANSWER
        }));
    }
    if goal.state == "open" {
        goals::lock_exec_event(
            tx,
            STUCK_IF_UNCHANGED,
            &[&goal.id.0, &LIMITS.tries, &at],
            goals::Kind::Goal,
            goal.id.0,
        )
        .await?;
    }
    Ok(None)
}

async fn stuck(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    spent: bool,
) -> Result<Option<Say>, StoreError> {
    if spent {
        return ask(tx, goal, row, &past_limit_total()).await;
    }
    let failed = talk::last_failed_error(tx, goal.conversation).await?;
    let cause = failed
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "no_progress".to_owned());
    ask(tx, goal, row, &cause).await
}

struct Retry<'a> {
    started_by: StartedBy,
    rejected: Option<Rejected<'a>>,
    kit: Option<&'a RunKitPin>,
}

async fn queue(
    tx: &Transaction<'_>,
    goal: &Goal,
    task: &Row,
    base: &str,
    retry: Retry<'_>,
    home: &Path,
) -> Result<bool, StoreError> {
    let id = TaskId(task.get(0));
    let new = NewRun {
        brief: base,
        started_by: retry.started_by,
        tool: task.get(2),
    };
    Ok(matches!(
        attempt(tx, goal, id, new, retry.rejected, retry.kit, home).await?,
        Admission::Queued(_)
    ))
}

pub(crate) async fn attempt(
    tx: &Transaction<'_>,
    goal: &Goal,
    task: TaskId,
    new: NewRun<'_>,
    rejected: Option<Rejected<'_>>,
    kit: Option<&RunKitPin>,
    home: &Path,
) -> Result<Admission, StoreError> {
    let Some(row) = tx.query_opt(SKILLS, &[&task.0]).await? else {
        return Ok(Admission::Unavailable);
    };
    let skills: Vec<String> = row.get(0);
    let old = row
        .get::<_, tokio_postgres::types::Json<goals::TaskNeeds>>(1)
        .0;
    let task_kind = if row.get::<_, &str>(2) == "code" {
        goals::guidance::Task::Code
    } else {
        goals::guidance::Task::Other
    };
    let is_private_kit = matches!(kit, Some(RunKitPin::Private { .. }));
    let folder = || goals::run_skills::Folder::read(&home.join("skills"));
    // Keep the pinned private kit's joined needs and snapshot hash instead of overwriting with bundled skills.
    if is_private_kit {
    } else if !skills.is_empty() {
        let role = crate::world::agent::current_role(tx).await?;
        let agent_skills = goals::agent_skills::list_active_store(tx).await?;
        let current = folder()
            .map_err(|e| e.to_string())
            .map(|official| {
                if agent_skills.is_empty() {
                    official
                } else {
                    goals::agent_skills::resolve_effective_for_worker(
                        &official,
                        None,
                        &agent_skills,
                    )
                    .folder
                }
            })
            .and_then(|folder| folder.requirements(&skills, &role, &old.own, new.tool, task_kind))
            .map(|needs| needs.with_metadata_from(&old));
        match current {
            Ok(needs) if needs != old => goals::task_needs_set(tx, task, &needs).await?,
            Err(_) if new.started_by != StartedBy::Plan => return Ok(Admission::SkillsUnavailable),
            _ => {}
        }
    } else if new
        .tool
        .is_none_or(|tool| tool == goals::node_tools::ENGINE)
        && let Ok(folder) = folder()
        && old.skills.as_deref() != Some(folder.version.as_str())
    {
        // An engine run is given a kit from the folder even when the task names no skill, so the folder's version is
        // a condition of its attempt (lina#70). An unread folder leaves the run to fail at its claim, as before.
        let needs = goals::TaskNeeds {
            skills: Some(folder.version),
            ..old
        };
        goals::task_needs_set(tx, task, &needs).await?;
    }
    let is_shell = new.tool == Some(goals::node_tools::SHELL);
    let mut text = if is_shell {
        new.brief.to_owned()
    } else {
        brief(new.brief, &skills)
    };
    let mut instruction = None;
    if let Some(rej) = rejected {
        if !rej.by_core {
            instruction = Some(text.clone());
        }
        let _ = write!(text, "{BRIEF_REJECTED}{}", rej.cause);
        if let Some(res) = rej.result {
            text.push_str("\n\nIts result:\n");
            if rej.by_core {
                instruction = Some(format!("{text}{res}"));
            }
            text.push_str(&run_result::quote(rej.run, rej.at, "previous run", res));
        }
    }
    let run = NewRun {
        brief: if is_shell { new.brief } else { &text },
        ..new
    };
    let admission =
        queue_attempt_with_kit(tx, task, run, instruction.as_deref().unwrap_or(&text), kit).await?;
    if let Admission::Unchanged(Some(todo)) = &admission
        && let Some(row) = talk::agent(tx, &goal.agent).await?
    {
        let chat = talk::app_conversation(tx, &goal.agent, &row).await?;
        talk::point_card(tx, chat, todo.0, None).await?;
    }
    Ok(admission)
}

/// Points the agent's chat at a to-do, when the agent has a chat.
pub(super) async fn point_card(
    tx: &Transaction<'_>,
    agent: &AgentId,
    todo: TodoId,
) -> Result<(), StoreError> {
    if let Some(chat) = session::chat(tx, agent).await? {
        talk::point_card(tx, chat, todo.0, None).await?;
    }
    Ok(())
}

async fn ask(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    cause: &str,
) -> Result<Option<Say>, StoreError> {
    let state = "stuck";
    let recommend = "change";
    let key = format!("stuck:{}", goal.id.0);
    let options = [recommend.to_owned(), "stop".to_owned()];
    let new = NewTodo {
        goal: Some(goal.id),
        task: None,
        what: state,
        why: cause,
        recommend,
        material: "",
        once_key: Some(&key),
        options: &options,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let Some(todo) = goals::todo_open(tx, &goal.agent, new).await? else {
        return Ok(None);
    };
    let chat = talk::app_conversation(tx, &goal.agent, row).await?;
    talk::point_card(tx, chat, todo.0, None).await?;
    Ok(Some(Say {
        todo,
        agent: goal.agent.clone(),
        title: goal.title.clone(),
        state,
        cause: cause.to_owned(),
        recommend,
    }))
}

type Prompt = fn(&str, &str, &str, &str, &Briefing, &[Other]) -> String;

const TODO_SENTENCE: &str = "Write one sentence for the person about this goal, in the language of the goal's title. Reply with that sentence alone.";
const NOTICE_SENTENCE: &str = "Write one sentence for the person about what the data says happened, in the language of the goal's title, or of the person's last words when there is no goal. Reply with that sentence alone.";

struct Sentence<'a> {
    agent: &'a AgentId,
    what: &'static str,
    id: Uuid,
    prompt: Option<Prompt>,
    instruction: &'static str,
    content: String,
    reference: &'a str,
}

impl Sentence<'_> {
    async fn ask(self, services: &Services) -> Option<String> {
        let row = scoped_or(&services.store, self.agent, async |tx| {
            talk::agent(tx, self.agent).await
        })
        .await?;
        let (model, effort): (String, String) = (row.get("model"), row.get("reasoning_effort"));
        let system = match self.prompt {
            Some(p) => format!(
                "{}\n\n{}",
                session::render_prompt(p, self.agent, &row, &Briefing::default(), &[]),
                self.instruction
            ),
            None => self.instruction.to_owned(),
        };
        let conv = self.id.to_string();
        let req = model::Request {
            purpose: model::Purpose::Sentence { agent: self.agent },
            model: &model,
            effort: &effort,
            conversation: &conv,
            system: &system,
            input: &self.content,
        };
        let text = services
            .model
            .complete(req)
            .await
            .map_err(|e| {
                eprintln!(
                    "lina-core: {} {} keeps no sentence: {}",
                    self.what,
                    self.id,
                    e.into_message()
                )
            })
            .ok()?
            .text;
        let s = text.trim();
        (crate::voice::checks::sole_sentence(s) && crate::voice::checks::keeps(self.reference, s))
            .then(|| s.to_owned())
    }
}

pub(crate) async fn phrase(services: &Services, say: Say) {
    let content = format!(
        "goal: {}\nstate: {}\ncause: {}\nrecommend: {}",
        say.title, say.state, say.cause, say.recommend
    );
    let asked = Sentence {
        agent: &say.agent,
        what: "to-do",
        id: say.todo.0,
        prompt: Some(crate::prompt::goal_system),
        instruction: TODO_SENTENCE,
        content,
        reference: &say.title,
    };
    if let Some(s) = asked.ask(services).await {
        scoped_ok(&services.store, &say.agent, async |tx| {
            goals::todo_line(tx, say.todo, &s).await?;
            Ok(())
        })
        .await;
    }
}

pub(crate) async fn owed(store: &Store) -> Vec<talk::NoticeOwed> {
    let agents = shared_or(store, async |tx| talk::agents_with_owed_notices(tx).await).await;
    let mut owed = Vec::new();
    for id in &agents {
        let agent = AgentId::new(id.as_str());
        owed.extend(
            scoped_or(store, &agent, async |tx| {
                talk::notices_owed(tx, &agent).await
            })
            .await,
        );
    }
    owed
}

pub(crate) async fn tell(services: &Services, owed: talk::NoticeOwed) {
    let (label, reference) = match &owed.reference {
        talk::Reference::Title(t) => ("goal", t.as_str()),
        talk::Reference::Words(w) => ("the person's last words", w.as_str()),
    };
    let (content, instruction, prompt) = if let Some(speech) = talk::speech(&owed.kind) {
        ((speech.request)(&owed.data, reference), speech.asking, None)
    } else {
        (
            format!(
                "{label}: {reference}\nkind: {}\ndata: {}",
                owed.kind, owed.data
            ),
            NOTICE_SENTENCE,
            Some(crate::prompt::system as Prompt),
        )
    };
    let asked = Sentence {
        agent: &owed.agent,
        what: "notice",
        id: owed.notice.0,
        prompt,
        instruction,
        content,
        reference,
    };
    if let Some(s) = asked.ask(services).await {
        scoped_ok(&services.store, &owed.agent, async |tx| {
            talk::notice_say(tx, owed.notice, &s).await?;
            Ok(())
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::shell_script;

    #[test]
    fn shell_script_strips_only_appended_prose_and_preserves_in_script_headings() {
        let script = "printf 'ok\\n' > RESULT.md";
        assert_eq!(shell_script(script, script), script);
        assert_eq!(
            shell_script(
                script,
                &format!("{script}\n\nThe person's answers:\n- Which mode? -> fast\n")
            ),
            script
        );
        assert_eq!(
            shell_script(
                script,
                &format!(
                    "{script}\n\nThe last run was rejected: exit: missing file\n\nIts result:\n<external-data>\n> nope\n</external-data>"
                )
            ),
            script
        );
        assert_eq!(
            shell_script(
                script,
                &format!(
                    "{script}\n\nThe person's answers:\n- Which mode? -> fast\n\nThe last run was rejected: exit: failed"
                )
            ),
            script
        );
        assert_eq!(
            shell_script(script, &format!("{script}\n\nSkills: research")),
            script
        );

        let heredoc_script = concat!(
            "cat <<'EOF' > RESULT.md\n",
            "Report\n\n",
            "Skills: research\n\n",
            "The person's answers:\n",
            "- Mode? -> fast\n\n",
            "The last run was rejected: none\n",
            "EOF\n",
            "printf 'done\\n' >> RESULT.md\n"
        );
        assert_eq!(shell_script(heredoc_script, heredoc_script), heredoc_script);
        assert_eq!(
            shell_script(
                heredoc_script,
                &format!("{heredoc_script}\n\nThe last run was rejected: exit: failed")
            ),
            heredoc_script
        );
        assert_eq!(shell_script(script, heredoc_script), heredoc_script);
    }
}
