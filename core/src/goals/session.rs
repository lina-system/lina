//! The goal session (lina#1306): one goal, one conversation of kind `goal`.
//! Turns stand on a rendered digest; owner remarks elsewhere reach it via notes (re-sent if failed/interrupted).

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::LazyLock;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::application::tastes;
use crate::goals::drive::LIMITS;
use crate::goals::run::{LIMIT_WAIT_FLOOR, LIMIT_WAIT_TOTAL};
use crate::goals::run_result::{self, RunResult};
use crate::goals::stall::{self, Stalled};
use crate::goals::{self, GoalId, RunId, TaskId, fit};
use crate::memory::briefing;
use crate::memory::summaries::{self, Earlier};
use crate::playbook::Pair;
use crate::prompt;
use crate::quoted;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::goals::{self as talk, Input, Kind, Opener, OwnerWords, Said, Turn};
use crate::text::one_line;
use crate::world::others::{Other, others};
use crate::world::{self, responsibilities};

const OF_CONVERSATION: &str = "SELECT goal_id, agent, conversation_id, title, state FROM goals.goals WHERE conversation_id = $1";
const OF_GOAL: &str =
    "SELECT goal_id, agent, conversation_id, title, state FROM goals.goals WHERE goal_id = $1";
const OF_GOAL_FOR_SHARE: &str = "SELECT goal_id, agent, conversation_id, title, state FROM goals.goals WHERE goal_id = $1 FOR SHARE";
const ITEM_PLACE: &str = "SELECT coalesce(g.agent, i.agent), g.conversation_id, w.once_key,
           CASE WHEN g.goal_id = i.item_id THEN g.state END
    FROM goals.items i LEFT JOIN goals.goals g ON g.conversation_id = i.conversation_id
    LEFT JOIN goals.todos w ON w.todo_id = i.item_id WHERE i.item_id = $1";
const TASK: &str = "SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND n = $2";
/// A goal that follows another was opened by the person's correction, whose pictures and forwarded or pasted text its
/// first turns read.
const FOLLOWS: &str = "SELECT follows IS NOT NULL FROM goals.goals WHERE goal_id = $1";
/// For a linked goal, the agent that handed the part down.
const HANDED_BY: &str = "SELECT p.agent
    FROM goals.goals g
    JOIN goals.tasks t ON t.task_id = g.task_id
    JOIN goals.goals p ON p.goal_id = t.goal_id
    WHERE g.goal_id = $1";
/// The person's decisions on the goal: the message each was said in, and the question of the goal's own card it answers.
/// An answer given on such a card makes no message, so it is read from the to-do, which holds the latest one only: no
/// answer there means that the person took it back. An approval is about its act, and a tick or a secret says no words.
const DECIDED: &str = "SELECT d.decision_id, d.message_id, w.what,
        CASE WHEN w.state = 'done' AND w.ended_by = 'person' THEN w.answer END, w.state_at
    FROM goals.decisions d LEFT JOIN goals.todos w ON w.todo_id = d.todo_id AND w.approval IS NULL
    WHERE d.goal_id = $1 AND d.origin = 'person' AND (d.message_id IS NOT NULL
        OR w.todo_id IS NOT NULL AND (w.state <> 'done' OR w.ended_by <> 'person' OR w.answer IS NOT NULL)
            AND NOT EXISTS (SELECT FROM goals.decisions l WHERE l.goal_id = d.goal_id AND l.todo_id = d.todo_id
                AND l.origin = 'person' AND l.decision_id > d.decision_id))";

/// What an open to-do's line says while the person has it on hold (lina#607).
macro_rules! on_hold {
    () => { "CASE WHEN w.on_hold_since IS NOT NULL THEN ' On hold by the person: do not go on with your recommendation until they answer or lift it.' ELSE '' END" };
}

/// Goal reading, decisions (data fallback for own writes), open to-dos, and run/wake counts.
const RECORD: &str = concat!("SELECT g.direction, s.reading, s.detail,
        ARRAY(SELECT jsonb_build_array(d.decision_id, coalesce(d.choice, d.data::text) || ' (' || d.origin || coalesce(', tier ' || d.tier, '') || ')') FROM ", super::drift::current!(), " d WHERE d.goal_id = g.goal_id ORDER BY d.decision_id),
        ARRAY(SELECT w.todo_id::text || ' ' || w.what || '. Why: ' || w.why || coalesce('. Recommended: ' || nullif(w.recommend, ''), '') || '.' || coalesce(' (task ' || t.n || ')', '') || ", on_hold!(), " FROM goals.todos w LEFT JOIN goals.tasks t ON t.task_id = w.task_id WHERE w.goal_id = g.goal_id AND w.state = 'open' ORDER BY w.created_at, w.todo_id),
        (SELECT count(*) FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = g.goal_id AND r.state_at >= g.state_at),
        g.wakes,
        g.expected, g.how, g.what
    FROM goals.goals g JOIN goals.goal_stand s USING (goal_id) WHERE g.goal_id = $1");

/// The kind keeps PostgreSQL from working out the standing of every goal in the store for a goal's few tasks.
static TASKS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT t.n, t.title, i.state, t.done_when, t.after, r.attempt, r.state, r.verified_by, r.cause, r.result, t.doer, t.line,
        CASE WHEN l.state = 'stopped' THEN l.state_why END, coalesce(({}), false), r.run_id,
        CASE WHEN r.state IN ('proven', 'accepted') THEN {} END, m.name, coalesce(r.tool, t.tool), r.state_at,
        t.purpose, t.needs->>'replaces', t.recheck, r.head, r.pull_request, p.head,
        (SELECT string_agg(c.name || CASE WHEN c.passed THEN ' passed' ELSE ' failed' END, ', ' ORDER BY c.name)
            FROM goals.pull_request_checks c WHERE c.run_id = r.run_id AND c.head = r.head AND c.name <> 'changed_tests'),
        (SELECT string_agg(n.note_id::text || ' ' || coalesce(n.outcome, 'pending'), ', ' ORDER BY n.at, n.note_id)
            FROM goals.run_notes n WHERE n.run_id = r.run_id),
        (SELECT c.detail FROM goals.pull_request_checks c
            WHERE c.run_id = r.run_id AND c.head = r.head AND c.name = 'changed_tests'),
        coalesce(t.needs -> 'at_delivery' = 'true'::jsonb, false),
        CASE WHEN t.needs -> 'at_delivery' = 'true'::jsonb
                AND t.needs #>> '{{delivery_check,run_id}}' = r.run_id::text
             THEN t.needs -> 'delivery_check' END,
        r.review_deadline, r.verification_outcome, r.cleanup_outcome, r.cleanup_error,
        d.task_id IS NOT NULL,
        CASE WHEN d.due_date IS NOT NULL THEN to_char(d.due_date, 'YYYY-MM-DD')
             WHEN d.due_at IS NOT NULL THEN to_char(d.due_at AT TIME ZONE d.zone, 'YYYY-MM-DD\"T\"HH24:MI:SS') || ' ' || d.zone END
    FROM goals.tasks t JOIN goals.items i ON i.item_id = t.task_id AND i.kind = 'task' LEFT JOIN goals.runs r ON r.task_id = t.task_id
        LEFT JOIN goals.task_deadlines d ON d.task_id = t.task_id
        LEFT JOIN goals.pull_requests p ON r.pull_request = '/forge/pulls/' || p.pull_request_id::text
        LEFT JOIN {} m ON m.node_id = r.node_id LEFT JOIN goals.goals l ON l.task_id = t.task_id
    WHERE t.goal_id = $1 AND ($2::int IS NULL OR t.n = $2) ORDER BY t.n, r.attempt",
        crate::goals::no_node(),
        super::artifact::output_names!(),
        crate::nodes::NODE_NAMES
    )
});

const PLANNED_TOOLS: &str = "SELECT DISTINCT tool FROM goals.tasks WHERE goal_id = $1 AND state = 'planned' AND tool IS NOT NULL";

/// Agent's goals, or all goals when `$1` is `watch_agent` (lina#1416, lina#1697).
const GOALS: &str = concat!(
    "SELECT g.goal_id, g.title, s.reading, s.detail, g.line, coalesce(a.name, g.agent), w.watches
    FROM goals.goals g JOIN ",
    super::stands!(concat!("agent = $1 OR ", world::read::watches!("$1"))),
    " s USING (goal_id) ",
    world::read::join_listed!("g.agent"),
    "
    CROSS JOIN (SELECT ",
    world::read::watches!("$1"),
    " AS watches) w
    WHERE w.watches OR g.agent = $1 ORDER BY g.created_at, g.goal_id"
);

macro_rules! place {
    () => { "coalesce('goal \"' || g.title || '\" (' || g.goal_id || ')' || coalesce(', task ' || t.n, ''), 'your conversation')" };
}
macro_rules! todos {
    ($cols:expr, $rest:expr) => {
        concat!("SELECT ", $cols, " FROM goals.todos w LEFT JOIN goals.goals g ON g.goal_id = w.goal_id LEFT JOIN goals.tasks t ON t.task_id = w.task_id WHERE w.keeper = $1 AND ", $rest)
    };
}
macro_rules! line {
    () => { concat!("w.todo_id::text || ' ' || w.what || '.' || CASE WHEN cardinality(w.options) > 0 THEN ' Choices: ' || array_to_string(w.options, ' / ') || '.' ELSE '' END || ", on_hold!(), " || ' Where: ' || ", place!()) };
}
macro_rules! answered_line {
    () => {
        concat!(
            "w.what || ' -> ' || coalesce(w.answer, '') || '. Where: ' || ",
            place!()
        )
    };
}

const OTHERS: &str = concat!(
    todos!(
        line!(),
        "w.state = 'open' AND w.goal_id IS DISTINCT FROM $2"
    ),
    " ORDER BY w.created_at, w.todo_id"
);
const ANSWERED: &str = concat!(
    todos!(
        answered_line!(),
        "w.state = 'done' AND w.ended_by = 'person' AND w.goal_id IS DISTINCT FROM $2
        AND NOT (w.goal_id IS NULL AND coalesce(w.answer, '') = '')
        AND w.state_at > $3::timestamptz"
    ),
    " ORDER BY w.state_at, w.todo_id"
);
const LIVE_TODOS: &str = concat!(
    todos!(concat!("w.todo_id::text, ", line!()), "w.state = 'open'"),
    " ORDER BY w.created_at, w.todo_id"
);
const ANSWERED_APP: &str = concat!(
    todos!(
        answered_line!(),
        "w.state = 'done' AND w.ended_by = 'person' AND w.goal_id IS NOT NULL
        AND w.state_at > $2::timestamptz"
    ),
    " ORDER BY w.state_at, w.todo_id"
);

const READINGS: [&str; 5] = ["not_started", "running", "waiting", "stuck", "stopped"];
const EARLIER: usize = 8;
/// As much of a summary as a search hit shows.
const SUMMARY_OPENING: usize = 500;
const FORGOTTEN: &str = "This item was forgotten.";
const SAID: &str = "The person said about this goal:";
const WORDS: &str = "the person wrote in this goal's conversation; their message follows.";
const NOTE: &str = "a message was delivered to this goal's conversation; it follows.";
pub(crate) const UNSERVED: &str = "the core no longer serves this agent";

pub struct Goal {
    pub id: GoalId,
    pub agent: AgentId,
    pub conversation: Uuid,
    pub title: String,
    pub state: String,
}

pub(crate) fn from_row(r: &Row) -> Goal {
    Goal {
        id: GoalId(r.get(0)),
        agent: AgentId::new(r.get::<_, String>(1)),
        conversation: r.get(2),
        title: r.get(3),
        state: r.get(4),
    }
}

/// An agent the core serves: the only kind that can take handed work (`goals::handoff`).
pub struct Taker {
    pub(super) agent: AgentId,
    pub(super) row: Row,
}

impl Taker {
    pub fn agent(&self) -> &AgentId {
        &self.agent
    }
}

/// `None` when the core does not serve the agent. Reads the agent's own row, so the caller's scope is the agent's.
pub async fn taker(tx: &Transaction<'_>, agent: &AgentId) -> Result<Option<Taker>, StoreError> {
    let row = talk::agent(tx, agent).await?;
    Ok(row.map(|row| Taker {
        agent: agent.clone(),
        row,
    }))
}

/// Outside the goals domain a goal opens through `handoff`, which takes only a title that names one piece of work.
#[expect(
    clippy::too_many_arguments,
    reason = "the goal's agent row, and the title, direction, task, purpose, area and expected line it opens with"
)]
pub(super) async fn open(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    title: &str,
    direction: &str,
    task: Option<TaskId>,
    purpose: Option<&str>,
    area: Option<&str>,
    expected: Option<&str>,
) -> Result<GoalId, StoreError> {
    let conv = fresh_conversation(tx, agent, system(tx, agent, row).await?).await?;
    let goal = match expected {
        Some(expected) => {
            goals::goal::goal_open_expected(
                tx, agent, conv, title, direction, area, purpose, expected,
            )
            .await?
        }
        None => goals::goal_open(tx, agent, conv, title, direction, area, purpose).await?,
    };
    if let Some(task) = task {
        goals::goal_link(tx, goal, task).await?;
    }
    Ok(goal)
}

pub(super) async fn fresh_conversation(
    tx: &Transaction<'_>,
    agent: &AgentId,
    rendered: (String, Vec<briefing::RuleReceipt>),
) -> Result<Uuid, StoreError> {
    talk::create_conversation(tx, agent, rendered).await
}

#[cfg(feature = "test-tools")]
pub(crate) async fn system_prompt(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
) -> Result<(String, Vec<briefing::RuleReceipt>), StoreError> {
    system(tx, agent, row).await
}

async fn system(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
) -> Result<(String, Vec<briefing::RuleReceipt>), StoreError> {
    let b = briefing::render(tx, agent, row.get("own_timezone")).await?;
    let others = others(tx, agent).await?;
    let text = render_prompt(prompt::goal_system, agent, row, &b, &others);
    let text = with_own(tx, agent, text, &[]).await?;
    Ok((text, b.rule_receipts().to_vec()))
}

/// Adds what is the agent's own: the work it handles by default, and its tastes from real episodes, marked by what it has
/// `said` in this goal.
async fn with_own(
    tx: &Transaction<'_>,
    agent: &AgentId,
    text: String,
    said: &[String],
) -> Result<String, StoreError> {
    let note = responsibilities::prompt_note(tx, agent).await?;
    let text = responsibilities::apply_note(text, note.as_deref());
    Ok(match tastes::goal_block(tx, said).await? {
        Some(block) => format!("{text}\n\n{block}"),
        None => text,
    })
}

async fn system_for_goal(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    goal: Uuid,
) -> Result<(String, Vec<briefing::RuleReceipt>), StoreError> {
    if super::transfer::received(tx, conversation).await? {
        // Keep received handoffs scoped to their accepted data instead of injecting shared person lines.
        let b = briefing::render_rules_for_goal(tx, row.get("own_timezone"), goal).await?;
        let text = render_prompt(prompt::goal_system, agent, row, &b, &[]);
        return Ok((text, b.rule_receipts().to_vec()));
    }
    let b = briefing::render_for_goal(tx, agent, row.get("own_timezone"), goal).await?;
    let others = others(tx, agent).await?;
    let text = render_prompt(prompt::goal_system, agent, row, &b, &others);
    let said = talk::said_in(tx, agent, conversation).await?;
    let text = with_own(tx, agent, text, &said).await?;
    Ok((text, b.rule_receipts().to_vec()))
}

pub(crate) fn render_prompt(
    p: fn(&str, &str, &str, &str, &briefing::Briefing, &[Other]) -> String,
    agent: &AgentId,
    row: &Row,
    b: &briefing::Briefing,
    others: &[Other],
) -> String {
    p(
        agent.as_str(),
        row.get("display_name"),
        row.get("specialty"),
        row.get("persona"),
        b,
        others,
    )
}

/// Re-renders stored system prompt when fixed rules changed or any briefing line/compiled text is no longer fresh.
pub(crate) async fn keep_rules(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    let (stored, stored_rules) = talk::stored_prompt(tx, turn.conversation).await?;
    let goal = of_conversation(tx, turn.conversation)
        .await?
        .map(|g| g.id.0);
    let timezone = world::read::timezone(tx, &turn.agent).await?;
    let timezone = timezone.as_deref();
    let rules = match goal {
        Some(goal_id) => briefing::rules_for_goal(tx, timezone, goal_id).await?,
        None => briefing::rules(tx, timezone).await?,
    };
    let is_fresh = match goal {
        Some(goal_id) => {
            briefing::fresh_for_goal(tx, &turn.agent, timezone, &stored, goal_id).await?
        }
        None => briefing::fresh(tx, &turn.agent, timezone, &stored).await?,
    };
    let note = responsibilities::prompt_note(tx, &turn.agent).await?;
    if !briefing::holds_rules(&stored, &rules)
        || !is_fresh
        || !responsibilities::prompt_matches(&stored, note.as_deref())
    {
        if let Some(agent_row) = talk::agent(tx, &turn.agent).await? {
            let (sys, receipts) = match goal {
                Some(goal_id) => {
                    system_for_goal(tx, &turn.agent, &agent_row, turn.conversation, goal_id).await?
                }
                None => system(tx, &turn.agent, &agent_row).await?,
            };
            talk::set_rendered_prompt(tx, turn.conversation, &sys, &receipts).await?;
        }
    } else if stored_rules.as_array().is_some_and(Vec::is_empty) && !rules.is_empty() {
        let receipts = match goal {
            Some(goal_id) => {
                briefing::prompt_rule_receipts_for_goal(tx, timezone, &stored, goal_id).await?
            }
            None => briefing::prompt_rule_receipts(tx, timezone, &stored).await?,
        };
        if !receipts.is_empty() {
            talk::set_prompt_rules(tx, turn.conversation, &receipts).await?;
        }
    }
    Ok(())
}

/// Rechecks `stored` against live memory policy right before dispatch; on stale briefing, re-renders and
/// stores the new system prompt in the same transaction.
pub(crate) async fn refresh_prompt_if_stale(
    tx: &Transaction<'_>,
    turn: &Turn,
    stored: &str,
) -> Result<Option<(String, Vec<briefing::RuleReceipt>)>, StoreError> {
    let goal = of_conversation(tx, turn.conversation)
        .await?
        .map(|g| g.id.0);
    let timezone = world::read::timezone(tx, &turn.agent).await?;
    let timezone = timezone.as_deref();
    let rules = match goal {
        Some(goal_id) => briefing::rules_for_goal(tx, timezone, goal_id).await?,
        None => briefing::rules(tx, timezone).await?,
    };
    let is_fresh = match goal {
        Some(goal_id) => {
            briefing::fresh_for_goal(tx, &turn.agent, timezone, stored, goal_id).await?
        }
        None => briefing::fresh(tx, &turn.agent, timezone, stored).await?,
    };
    let note = responsibilities::prompt_note(tx, &turn.agent).await?;
    if briefing::holds_rules(stored, &rules)
        && is_fresh
        && responsibilities::prompt_matches(stored, note.as_deref())
    {
        return Ok(None);
    }
    let agent_row = talk::required_agent(tx, &turn.agent).await?;
    let (sys, receipts) = match goal {
        Some(goal_id) => {
            system_for_goal(tx, &turn.agent, &agent_row, turn.conversation, goal_id).await?
        }
        None => system(tx, &turn.agent, &agent_row).await?,
    };
    talk::set_rendered_prompt(tx, turn.conversation, &sys, &receipts).await?;
    Ok(Some((sys, receipts)))
}

pub(crate) struct ItemPlace {
    pub agent: AgentId,
    pub conversation: Option<Uuid>,
    pub once_key: Option<String>,
    pub goal_state: Option<String>,
}

pub(crate) async fn item_place(
    tx: &Transaction<'_>,
    item: Uuid,
) -> Result<Option<ItemPlace>, StoreError> {
    Ok(tx
        .query_opt(ITEM_PLACE, &[&item])
        .await?
        .map(|row| ItemPlace {
            agent: AgentId::new(row.get::<_, String>(0)),
            conversation: row.get(1),
            once_key: row.get(2),
            goal_state: row.get(3),
        }))
}

pub(crate) async fn final_record(tx: &Transaction<'_>, turn: &Turn) -> Result<bool, StoreError> {
    let sql =
        "SELECT EXISTS(SELECT FROM goals.goals WHERE conversation_id = $1 AND final_turn = $2)";
    Ok(tx
        .query_one(sql, &[&turn.conversation, &turn.id])
        .await?
        .get(0))
}

pub(crate) async fn rounds_spent(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    // A forget holds this lock when it reaches the goal.
    goals::lock(tx).await?;
    let sql = "UPDATE goals.goals SET limit_reason = 'rounds'
        WHERE conversation_id = $1 AND state = 'open' AND limit_reason IS NULL";
    tx.execute(sql, &[&turn.conversation]).await?;
    Ok(())
}

/// The turn's goal waits for the reset of the model limit that ended the turn. The turn gives back the try it was
/// counted as and keeps its place among the wakes, which bound the spend. A wait past the total leaves the goal stuck
/// instead, and the next wait starts a new total.
const LIMITED: &str = "WITH wait AS (
        SELECT goal_id, CASE WHEN limit_waited > make_interval(secs => $5) THEN interval '0' ELSE limit_waited END
            + greatest($3::timestamptz - greatest(now(), limit_until), make_interval(secs => $4)) AS waited
        FROM goals.goals WHERE conversation_id = $1 AND state IN ('open', 'stopped')
    ), judged AS (SELECT goal_id, waited, waited <= make_interval(secs => $5) AS fits FROM wait)
    UPDATE goals.goals g SET limit_waited = j.waited, limit_until = CASE WHEN j.fits THEN $3::timestamptz END,
        wake_tries = CASE WHEN NOT j.fits THEN greatest(g.wake_tries, $6)
            WHEN g.wake_turn = $2 THEN greatest(g.wake_tries - 1, 0) ELSE g.wake_tries END,
        wakes = g.wakes + CASE WHEN g.wake_turn = $2 THEN 0 ELSE 1 END,
        final_turn = CASE WHEN j.fits AND g.final_turn = $2 THEN NULL ELSE g.final_turn END
    FROM judged j WHERE g.goal_id = j.goal_id RETURNING g.goal_id";

pub(crate) async fn limited(
    tx: &Transaction<'_>,
    turn: &Turn,
    resets: SystemTime,
) -> Result<(), StoreError> {
    goals::lock(tx).await?;
    let (floor, total) = (
        LIMIT_WAIT_FLOOR.as_secs_f64(),
        LIMIT_WAIT_TOTAL.as_secs_f64(),
    );
    let tries = i32::try_from(LIMITS.tries).expect("the tries of a goal are few");
    let params: goals::Params<'_> = &[
        &turn.conversation,
        &turn.id,
        &resets,
        &floor,
        &total,
        &tries,
    ];
    if let Some(goal) = goals::query_opt_col(tx, LIMITED, params).await? {
        goals::event(tx, goals::Kind::Goal, goal).await?;
    }
    Ok(())
}

/// A completed turn ends the wait: the session can answer again, and the next limit starts a new total.
pub(crate) async fn limit_over(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    let waited = "SELECT goal_id FROM goals.goals WHERE conversation_id = $1 AND limit_waited > interval '0'";
    if let Some(goal) = goals::query_opt_col(tx, waited, &[&turn.conversation]).await? {
        let over = "UPDATE goals.goals SET limit_until = NULL, limit_waited = interval '0' WHERE goal_id = $1";
        goals::lock_exec_event(tx, over, &[&goal], goals::Kind::Goal, goal).await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Destination {
    pub id: Uuid,
    pub outcome: bool,
}

pub(crate) enum Received {
    Admitted(Turn),
    Unavailable,
    Continue(Option<Value>),
}

/// Receives owner input directed at a goal's item/screen before any turn runs.
#[expect(
    clippy::too_many_arguments,
    reason = "matches the admission transaction, agent, row, target destination, and input"
)]
pub(crate) async fn receive_owner_input(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    item: Option<Uuid>,
    direct_goal: Option<Destination>,
    id: Uuid,
    input: &Input,
    mut native: Option<Value>,
) -> Result<Received, StoreError> {
    if let Some(destination) = direct_goal
        && !lock_destination(tx, destination, conversation).await?
    {
        return Ok(Received::Unavailable);
    }
    if let Some(source) = &input.source {
        // Take the goal writers' lock before checking the destination. A source instruction never answers a card.
        tx.execute(crate::events::LOCK, &[]).await?;
        let Some(destination) = of_conversation(tx, conversation).await? else {
            return Ok(Received::Unavailable);
        };
        if destination.state != "open"
            || destination.agent != *agent
            || Some(destination.id.0) != item
        {
            return Ok(Received::Unavailable);
        }
        native.get_or_insert_with(|| json!({}))["desk_source"] = json!(source);
        let turn = admit_words(tx, &destination, row, id, input, native).await?;
        talk::insert_note(
            tx,
            &turn,
            "The person attached a saved Desk source. Workers on tasks added this turn receive it separately if allowed. Do not assume they used it.",
            json!({"note": {"source_attached": true}}),
        )
        .await?;
        return Ok(Received::Admitted(turn));
    }
    Ok(Received::Continue(native))
}

/// Receives an owner message steered into a running goal turn before `talk` delivers it to the engine.
pub(crate) async fn receive_steer(
    tx: &Transaction<'_>,
    turn: &Turn,
    message: &str,
    input: &Input,
    timezone: &str,
    item: Option<Uuid>,
    direct_goal: Option<Destination>,
) -> Result<Option<String>, StoreError> {
    if let Some(goal) = direct_goal
        && !lock_destination(tx, goal, turn.conversation).await?
    {
        return Ok(None);
    }
    talk::insert_owner_steer(tx, turn, message, input, timezone, item)
        .await
        .map(Some)
}

pub(crate) async fn lock_destination(
    tx: &Transaction<'_>,
    goal: Destination,
    conversation: Uuid,
) -> Result<bool, StoreError> {
    tx.execute(crate::events::LOCK, &[]).await?;
    let state = if goal.outcome { "done" } else { "open" };
    let sql = "SELECT FROM goals.goals WHERE goal_id=$1 AND conversation_id=$2
        AND agent=public.lina_current_agent() AND state=$3 FOR UPDATE";
    Ok(tx
        .query_opt(sql, &[&goal.id, &conversation, &state])
        .await?
        .is_some())
}

pub async fn of_conversation(tx: &Transaction<'_>, conv: Uuid) -> Result<Option<Goal>, StoreError> {
    Ok(tx
        .query_opt(OF_CONVERSATION, &[&conv])
        .await?
        .as_ref()
        .map(from_row))
}

pub async fn of_goal(tx: &Transaction<'_>, goal: GoalId) -> Result<Option<Goal>, StoreError> {
    Ok(tx
        .query_opt(OF_GOAL, &[&goal.0])
        .await?
        .as_ref()
        .map(from_row))
}

/// Reads a goal while holding `FOR SHARE` so state transitions wait until the caller commits.
pub async fn of_goal_for_share(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<Goal>, StoreError> {
    Ok(tx
        .query_opt(OF_GOAL_FOR_SHARE, &[&goal.0])
        .await?
        .as_ref()
        .map(from_row))
}

pub(crate) async fn task(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<Option<TaskId>, StoreError> {
    Ok(tx
        .query_opt(TASK, &[&goal.0, &n])
        .await?
        .map(|r| TaskId(r.get(0))))
}

pub(crate) async fn chat(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Option<Uuid>, StoreError> {
    match talk::agent(tx, agent).await? {
        Some(row) => Ok(Some(talk::app_conversation(tx, agent, &row).await?)),
        None => Ok(None),
    }
}

/// A rendered digest and what its message keeps of it in `native`: the section sizes, the summaries it carries, which
/// dispatch checks again and records as read, and the messages it quotes.
pub(crate) struct Digest {
    pub body: String,
    native: Value,
    quotes: Vec<Quote>,
}

impl Digest {
    /// The members for a row in which `rest` follows the body.
    pub(crate) fn native(&self, rest: &str) -> Value {
        let rest = rest.chars().count();
        let mut native = self.native.clone();
        native["quoted"] = json!(quotes_before(&self.quotes, rest));
        native
    }
}

/// The text of `message` between two distances from the end, in characters. A forget takes it out by these (migration
/// 0431). Text that changes before it, as a withdrawn summary does, does not move it.
#[derive(Clone, Copy, Serialize)]
struct Quote {
    message: i64,
    from: usize,
    to: usize,
}

fn quotes_before(quotes: &[Quote], rest: usize) -> Vec<Quote> {
    quotes
        .iter()
        .map(|q| Quote {
            from: q.from + rest,
            to: q.to + rest,
            ..*q
        })
        .collect()
}

/// An item of a digest or note with the messages it quotes.
struct Quoting {
    item: String,
    quotes: Vec<Quote>,
}

impl Quoting {
    fn new(prefix: &str, message: i64, words: &str, outside: Option<(i64, String)>) -> Self {
        // A quoted line must not pass for one of the digest's own summary lines, which migration 0430 rewrites.
        let nested = |text: &str| text.replace("\n- [sum:", "\n  - [sum:");
        let mut words = nested(words);
        let mut quotes = Vec::new();
        // Text the person forwarded or pasted with the message goes along in its quoted block, so the goal reads it as
        // outside data.
        if let Some((message, block)) = outside {
            let block = nested(&block);
            words = format!("{}\n{block}", words.trim_end());
            quotes.push(Quote {
                message,
                from: block.chars().count(),
                to: 0,
            });
        }
        quotes.push(Quote {
            message,
            from: words.chars().count(),
            to: 0,
        });
        Self {
            item: format!("{prefix}{words}"),
            quotes,
        }
    }
}

/// Appends each section that has items, and measures their quotes from the end of the last.
fn quoting_sections(lines: &mut Vec<String>, sections: Vec<(&str, Vec<Quoting>)>) -> Vec<Quote> {
    let mut items: Vec<Quoting> = Vec::new();
    for (heading, quoting) in sections {
        if !quoting.is_empty() {
            items.push(Quoting {
                item: heading.to_owned(),
                quotes: Vec::new(),
            });
            items.extend(quoting);
        }
    }
    let (mut quotes, mut rest) = (Vec::new(), 0);
    for quoting in items.iter().rev() {
        quotes.extend(quotes_before(&quoting.quotes, rest));
        rest += quoting.item.chars().count() + 1;
    }
    lines.extend(items.into_iter().map(|quoting| quoting.item));
    quotes
}

/// The request ledger of the goal. An item that repeats what the person sent quotes their message, also when an edit has
/// changed that since, and says so once the message is forgotten: the ledger's own rows are not changed here. An item that
/// holds the title of a goal quotes nothing, since a title stays.
async fn ledger_items(tx: &Transaction<'_>, goal: GoalId) -> Result<Vec<Quoting>, StoreError> {
    let lines = super::ledger::digest_lines(tx, goal).await?;
    let turns: Vec<Uuid> = lines
        .iter()
        .flat_map(|line| [line.turn, line.decision])
        .flatten()
        .collect();
    let messages: Vec<i64> = lines.iter().filter_map(|line| line.message).collect();
    let rows = talk::owner_rows(tx, &turns, &messages).await?;
    Ok(lines
        .into_iter()
        .map(|line| {
            let sources: Vec<&talk::OwnerRow> = rows
                .iter()
                .filter(|row| match line.message {
                    Some(message) => row.message == message,
                    None => row.turn.is_some() && [line.turn, line.decision].contains(&row.turn),
                })
                .filter(|_| line.sent)
                .collect();
            let source = sources
                .iter()
                .find(|row| one_line(&row.content).contains(&line.summary))
                .or_else(|| sources.iter().find(|row| row.forgotten))
                .or_else(|| sources.first());
            let before = format!("- {}", line.before);
            let mut item = match source {
                Some(row) if !row.forgotten => {
                    Quoting::new(&before, row.message, &line.summary, None)
                }
                _ => {
                    let summary = if source.is_some() {
                        FORGOTTEN
                    } else {
                        &line.summary
                    };
                    Quoting {
                        item: format!("{before}{summary}"),
                        quotes: Vec::new(),
                    }
                }
            };
            item.item.push_str(&line.after);
            item.quotes = quotes_before(&item.quotes, line.after.chars().count());
            item
        })
        .collect())
}

pub(crate) async fn render_digest(
    tx: &Transaction<'_>,
    goal: &Goal,
    turn: Uuid,
    budget: usize,
) -> Result<Digest, StoreError> {
    digest(tx, goal, turn, budget, Some(turn)).await
}

fn earlier_item(stretch: &Earlier) -> (Option<i64>, fit::Item) {
    match stretch {
        Earlier::Summarised { id, dates, text } => {
            let line = |opening| format!("- [sum:{id}] {dates}: {opening}");
            let whole = line(fit::opening(text, SUMMARY_OPENING));
            (Some(*id), (whole, line(fit::clip(text))))
        }
        Earlier::Unsummarised(turns) => {
            let (first, last) = (&turns[0], &turns[turns.len() - 1]);
            let line = format!(
                "- Not summarised yet: {} turns, {} to {}, from msg:{} to msg:{}",
                turns.len(),
                first.day,
                last.day,
                first.uid,
                last.uid
            );
            (None, (line.clone(), line))
        }
    }
}

async fn digest(
    tx: &Transaction<'_>,
    goal: &Goal,
    turn: Uuid,
    budget: usize,
    before_turn: Option<Uuid>,
) -> Result<Digest, StoreError> {
    let (g, a) = (&goal.id.0, goal.agent.as_str());
    let record = tx.query_one(RECORD, &[g]).await?;
    let tasks = tx.query(TASKS.as_str(), &[g, &None::<i32>]).await?;
    let planned: Vec<String> = tx
        .query(PLANNED_TOOLS, &[g])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let needed = if planned.is_empty() {
        Vec::new()
    } else {
        crate::nodes::failing_for_tools(tx, &goal.agent, &planned).await?
    };
    let mut entries = match before_turn {
        Some(cutoff) => {
            talk::history_entries_before(tx, &goal.agent, &goal.conversation.to_string(), cutoff)
                .await?
        }
        None => talk::recent_history(tx, &goal.agent, goal.conversation, EARLIER + 1).await?,
    };
    let recent = entries.split_off(entries.len().saturating_sub(EARLIER));
    // Point to every turn before the quoted entries, and to the first quoted turn too when only part of it is quoted.
    let (stretch_ids, earlier): (Vec<Option<i64>>, Vec<fit::Item>) = match entries.last() {
        Some(unseen) => {
            summaries::earlier(tx, goal.conversation, unseen.place.max(recent[0].place - 1))
                .await?
                .iter()
                .map(earlier_item)
                .unzip()
        }
        None => Default::default(),
    };
    let recent = recent.iter().map(earlier_entry).collect();
    let said = match before_turn {
        Some(cutoff) => said_items(talk::said_for_turn(tx, &goal.agent, cutoff).await?),
        None => said(tx, goal, turn).await?,
    };
    let others = tx.query(OTHERS, &[&a, g]).await?;
    let answered = match talk::last_turn_start_excluding(tx, goal.conversation, turn).await? {
        Some(since) => tx.query(ANSWERED, &[&a, g, &since]).await?,
        None => Vec::new(),
    };
    let proven = crate::nodes::proven_tools(tx).await?;
    let (direction, reading): (&str, &str) = (record.get(0), record.get(1));
    let dir = match talk::opening_message_id(tx, &goal.agent, goal.id.0).await? {
        Some(m) => format!("Direction, the person's from message {m}: {direction}"),
        None => format!("Direction: {direction}"),
    };
    let mut lines = vec![format!("Goal: {}", goal.title), dir];
    if let Some(expected) = record.get::<_, Option<&str>>("expected") {
        lines.push(format!("Expected: {expected}"));
    }
    if let Some(row) = tx.query_opt(HANDED_BY, &[g]).await? {
        let from_id: &str = row.get(0);
        let from_name = crate::world::others::others(tx, &goal.agent)
            .await?
            .into_iter()
            .find(|o| o.id == from_id)
            .map(|o| o.name)
            .unwrap_or_default();
        let who = if from_name.is_empty() || from_name == from_id {
            format!("Handed by: {from_id}")
        } else {
            format!("Handed by: {from_name}, id {from_id}")
        };
        lines.push(who);
        let card = briefing::agent_card(tx, &goal.agent, &AgentId::new(from_id)).await?;
        if !card.is_empty() {
            lines.push(String::new());
            lines.push(card);
            lines.push(String::new());
        }
    }
    super::transfer::outstanding(tx, goal.conversation, &mut lines).await?;
    lines.push(format!("Stand: {reading}"));
    let col = |i| record.get::<_, Vec<String>>(i);
    let mut detail = col(2);
    let waiting = super::access::waiting(tx, &[*g]).await?;
    waiting.tell(*g, &mut detail);
    lines.extend(bullets(&detail));
    if let Some(pair) = record
        .get::<_, Option<&str>>("how")
        .and_then(|how| Pair::of(how, record.get("what")))
    {
        let target = pair
            .what
            .map_or_else(String::new, |what| format!("target {}, ", what.key));
        let criteria: Vec<String> = pair.criteria().map(str::to_owned).collect();
        let heading = format!(
            "Plan by these criteria and check each result against them ({target}method {}):",
            pair.how.key
        );
        section_bullets(&mut lines, &heading, &criteria);
    }
    let decisions = record
        .get::<_, Vec<Json<(i64, String)>>>(3)
        .into_iter()
        .map(|Json((id, text))| {
            (
                format!("- {text}"),
                format!("- {} (decision:{id})", fit::clip(&text)),
            )
        })
        .collect();
    let ledger = ledger_items(tx, goal.id).await?;
    let (tasks, results) = plan(&tasks);
    let (runs, wakes): (i64, i32) = (record.get(5), record.get(6));
    lines.extend(super::duty::digest_lines(tx, goal.id, runs, wakes).await?);
    let start = lines.join("\n");
    lines.clear();
    let ledger_quotes = quoting_sections(&mut lines, vec![("Request ledger:", ledger)]);
    let ledger_end = lines.len();
    section_bullets(&mut lines, "Proven tools:", &proven_lines(&proven));
    section_bullets(&mut lines, "Failing tools this plan needs:", &needed);
    section_bullets(&mut lines, "Open to-dos:", &col(4));
    section_bullets(&mut lines, "Your other open to-dos:", &texts(&others));
    section_bullets(
        &mut lines,
        "Answered by the person since your last turn:",
        &texts(&answered),
    );
    lines.push(format!(
        "Limits used: {runs} of {} runs, {wakes} of {} wakes.",
        LIMITS.runs, LIMITS.wakes
    ));
    let mut quotes = quoting_sections(
        &mut lines,
        vec![("Earlier in this conversation:", recent), (SAID, said)],
    );
    let after_ledger = lines[ledger_end..]
        .iter()
        .map(|line| line.chars().count() + 1)
        .sum();
    quotes.extend(quotes_before(&ledger_quotes, after_ledger));
    let (body, sizes) = fit::digest(
        start,
        lines.join("\n"),
        decisions,
        tasks,
        results,
        earlier,
        budget,
    );
    let carried: Vec<i64> = stretch_ids
        .into_iter()
        .skip(sizes.earlier.left_out)
        .flatten()
        .collect();
    Ok(Digest {
        body,
        native: json!({"digest": sizes, "digest_summaries": carried}),
        quotes,
    })
}

/// The stalled runs no turn of the goal's session quoted yet. The turn that quotes one names its mark in its message, so
/// neither the time of the mark nor what else woke the session can lose or repeat it.
pub(super) async fn untold_stalls(
    tx: &Transaction<'_>,
    goal: &Goal,
) -> Result<Vec<Stalled>, StoreError> {
    let mut stalls = stall::standing(tx, goal.id).await?;
    if !stalls.is_empty() {
        let marks: Vec<i64> = stalls.iter().map(|s| s.mark).collect();
        let quoted = talk::stalls_quoted(tx, goal.conversation, &marks).await?;
        stalls.retain(|s| !quoted.contains(&s.mark));
    }
    Ok(stalls)
}

async fn wake_turn(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    id: Uuid,
    digest_uid: Option<String>,
    why: &str,
) -> Result<(Turn, String), StoreError> {
    // A forget takes this lock and then the conversation. Taking the conversation first would deadlock with it.
    tx.execute(crate::events::LOCK, &[]).await?;
    let choice = crate::settings::goal_model(tx).await?;
    let mut turn =
        talk::queue_turn_with_model(tx, &goal.agent, row, goal.conversation, id, choice).await?;
    // At two bytes per token, leave half the window for tools, notes and replies.
    let window = usize::try_from(row.get::<_, i32>("context_window")).unwrap_or(0);
    let (system, _) = talk::stored_prompt(tx, goal.conversation).await?;
    let timezone: &str = row.get("timezone");
    // Every turn quotes the stalls, whatever it was opened for: none would be told after it otherwise.
    let (mut marks, mut why) = (Vec::new(), why.to_owned());
    for stalled in untold_stalls(tx, goal).await? {
        marks.push(stalled.mark);
        why.push_str("\n\n");
        why.push_str(&stall::told(tx, &stalled).await?);
    }
    let header = "[LINA goal] YYYY-MM-DD HH:MM \n\n".len() + timezone.len();
    let budget =
        window.saturating_sub(system.len() + header + "\n\nWhy you are woken: ".len() + why.len());
    let digest = digest(tx, goal, turn.id, budget, None).await?;
    let uid = digest_uid.as_deref().unwrap_or(&turn.message);
    let why = format!("\n\nWhy you are woken: {why}");
    let body = format!("{}{why}", digest.body);
    let follows: bool = tx.query_one(FOLLOWS, &[&goal.id.0]).await?.get(0);
    let carried = if follows {
        talk::carried(tx, &goal.agent, goal.id.0, goal.conversation).await?
    } else {
        talk::Carried::default()
    };
    let rest = why + &crate::model::image_lines(carried.images.len());
    let mut native = digest.native(&rest);
    (native["note"], native["stalls"]) = (json!({}), json!(marks));
    let content = talk::insert_message(
        tx,
        &turn,
        uid,
        timezone,
        Said::Relayed(Opener::Goal, &body, &carried.images),
        Some(native),
    )
    .await?;
    talk::insert_carried(tx, &turn, &carried).await?;
    let handed = crate::model::text(&content, carried.images.len()).to_owned();
    talk::set_goal_digest(&mut turn, handed);
    Ok((turn, content))
}

pub async fn admit_wake(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    why: &str,
) -> Result<Turn, StoreError> {
    let (mut turn, content) = wake_turn(tx, goal, row, Uuid::new_v4(), None, why).await?;
    turn.content = content;
    Ok(turn)
}

#[cfg(feature = "test-tools")]
pub(super) async fn test_admit_wake(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
) -> Result<String, StoreError> {
    let goal = of_conversation(tx, conversation).await?.expect("a goal");
    let row = talk::agent(tx, agent).await?.expect("an agent");
    let turn = admit_wake(tx, &goal, &row, "The person sent a message.").await?;
    Ok(turn.content)
}

pub async fn admit_words(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    id: Uuid,
    input: &Input,
    native: Option<Value>,
) -> Result<Turn, StoreError> {
    // Digest precedes the owner's words so the request sees the state first.
    let (mut turn, _) = wake_turn(tx, goal, row, id, Some(talk::uid(&goal.agent)), WORDS).await?;
    let tz = row.get("timezone");
    turn.content =
        talk::insert_message(tx, &turn, &turn.message, tz, Said::Owner(input), native).await?;
    Ok(turn)
}

pub async fn admit_note(
    tx: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    id: Uuid,
    body: &str,
    native: Option<Value>,
) -> Result<Turn, StoreError> {
    // Digest precedes the note so the request sees the state first.
    let (mut turn, _) = wake_turn(tx, goal, row, id, Some(talk::uid(&goal.agent)), NOTE).await?;
    let tz = row.get("timezone");
    turn.content = talk::insert_message(
        tx,
        &turn,
        &turn.message,
        tz,
        Said::Core(Opener::Note, body),
        native,
    )
    .await?;
    Ok(turn)
}

/// Lock order: events::LOCK, then the conversation's row. `note` checks for drift under events::LOCK when the agent
/// watches, so its turn takes the lock before the setup writes the conversation's prompt.
pub(crate) async fn lock_drift(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let watches = concat!(
        "SELECT ",
        world::read::watches!("public.lina_current_agent()")
    );
    if tx.query_one(watches, &[]).await?.get(0) {
        tx.execute(crate::events::LOCK, &[]).await?;
    }
    Ok(())
}

pub async fn note(
    tx: &Transaction<'_>,
    turn: &Turn,
    kind: Kind,
    timezone: &str,
) -> Result<(), StoreError> {
    if matches!(kind, Kind::Goal) {
        hear(tx, turn, timezone).await?;
    } else if let Some((words, native)) = changed(tx, turn).await? {
        let uid = talk::uid(&turn.agent);
        talk::insert_message(
            tx,
            turn,
            &uid,
            timezone,
            Said::Core(Opener::Note, &words),
            Some(native),
        )
        .await?;
    }
    Ok(())
}

pub async fn hear(
    tx: &Transaction<'_>,
    turn: &Turn,
    timezone: &str,
) -> Result<Option<String>, StoreError> {
    let Some(goal) = of_conversation(tx, turn.conversation).await? else {
        return Ok(None);
    };
    let said = said(tx, &goal, turn.id).await?;
    if said.is_empty() {
        return Ok(None);
    }
    let mut lines = Vec::new();
    let quotes = quoting_sections(&mut lines, vec![(SAID, said)]);
    let words = lines.join("\n");
    let uid = talk::uid(&turn.agent);
    Ok(Some(
        talk::insert_message(
            tx,
            turn,
            &uid,
            timezone,
            Said::Core(Opener::Note, &words),
            Some(json!({"note": {}, "quoted": quotes})),
        )
        .await?,
    ))
}

async fn changed(tx: &Transaction<'_>, turn: &Turn) -> Result<Option<(String, Value)>, StoreError> {
    let agent = turn.agent.as_str();
    let rows = goals::query_standing(tx, GOALS, &[&agent]).await?;
    let watches = rows.first().is_some_and(|r| r.get::<_, bool>(6));
    if watches {
        super::drift::check(tx).await?;
    }
    let todos: Vec<(String, String)> = tx
        .query(LIVE_TODOS, &[&agent])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let (seen_goals, seen_todos) = talk::last_note_seen(tx, turn.conversation).await?;
    let goals: Vec<Uuid> = rows.iter().map(|r| r.get(0)).collect();
    let waiting = super::access::waiting(tx, &goals).await?;
    let (mut changed, mut live) = (Vec::new(), Map::new());
    for (r, goal) in rows.iter().zip(goals) {
        let mut detail = r.get(3);
        waiting.tell(goal, &mut detail);
        let id = goal.to_string();
        let line = live_line(r, &id, &detail, watches);
        let done = r.get::<_, &str>(2) == "done";
        if (!done || seen_goals.contains_key(&id)) && seen_goals.get(&id) != Some(&line) {
            changed.push(line.clone());
        }
        if !done {
            live.insert(id, Value::String(line));
        }
    }
    let live_todos: HashMap<String, String> = todos.iter().cloned().collect();
    let answered = match talk::last_note_or_turn_excluding(tx, turn.conversation, turn.id).await? {
        Some(since) => tx.query(ANSWERED_APP, &[&agent, &since]).await?,
        None => Vec::new(),
    };
    if changed.is_empty() && live_todos == seen_todos && answered.is_empty() {
        return Ok(None);
    }
    let mut words = Vec::new();
    let heading = if watches {
        "Goals of every agent changed since your last step:"
    } else {
        "Your goals changed since your last step:"
    };
    section_bullets(&mut words, heading, &changed);
    if watches && !changed.is_empty() {
        words.push(account(&rows));
    }
    if live_todos != seen_todos {
        let open = if todos.is_empty() {
            vec!["none".to_owned()]
        } else {
            todos.iter().map(|(_, l)| format!("- {l}")).collect()
        };
        section(
            &mut words,
            "Your open to-dos (when you number them for the person, start each line with the title as it is here):",
            open,
        );
    }
    section_bullets(&mut words, "The person answered:", &texts(&answered));
    Ok(Some((
        words.join("\n"),
        json!({"note": {"goals": live, "todos": live_todos}}),
    )))
}

pub(crate) fn texts(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|row| row.get(0)).collect()
}

fn account(rows: &[Row]) -> String {
    let counts: Vec<String> = READINGS
        .iter()
        .filter_map(|r| {
            let n = rows
                .iter()
                .filter(|row| row.get::<_, &str>(2) == *r)
                .count();
            (n > 0).then(|| format!("{n} {r}"))
        })
        .collect();
    let stuck: Vec<String> = rows
        .iter()
        .filter(|r| r.get::<_, &str>(2) == "stuck")
        .map(|r| {
            format!(
                "{} (goal {}, kept by {})",
                r.get::<_, &str>(1),
                r.get::<_, Uuid>(0),
                r.get::<_, &str>(5)
            )
        })
        .collect();
    let join = |v: Vec<String>, sep, empty: &str| {
        if v.is_empty() {
            empty.to_owned()
        } else {
            v.join(sep)
        }
    };
    format!(
        "Now: {}. Stuck now: {}.",
        join(counts, ", ", "no goal open"),
        join(stuck, "; ", "none")
    )
}

fn live_line(row: &Row, id: &str, detail: &[String], watches: bool) -> String {
    let (title, state, line): (&str, &str, &str) = (row.get(1), row.get(2), row.get(4));
    let mut out = if watches {
        format!(
            "{title} (goal {id}, kept by {}): {state}",
            row.get::<_, &str>(5)
        )
    } else {
        format!("{title} (goal {id}): {state}")
    };
    if !detail.is_empty() {
        let _ = write!(out, " - {}", detail.join("; "));
    }
    if !line.is_empty() {
        let _ = write!(out, ". {line}");
    }
    out
}

fn goal_ids(g: &Goal) -> (String, String) {
    (g.id.0.to_string(), g.conversation.to_string())
}

async fn said(tx: &Transaction<'_>, goal: &Goal, turn: Uuid) -> Result<Vec<Quoting>, StoreError> {
    let (g, c) = goal_ids(goal);
    Ok(said_items(
        talk::take_said(tx, &goal.agent, &g, &c, turn).await?,
    ))
}

fn said_items(told: Vec<talk::Told>) -> Vec<Quoting> {
    told.into_iter()
        .map(|told| {
            let prefix = format!("- message {}: ", told.message);
            let words = talk::words(&told.content);
            Quoting::new(&prefix, told.message, words, told.outside)
        })
        .collect()
}

/// What the person says in their decisions on the goal, newest first: the decision's id, their words with the question
/// of the card they answer, and when they said it. A decision recorded later on an older message is not the newer words.
/// Read in the scope of the goal's agent, whose messages they are.
pub(crate) async fn person_words(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<(i64, OwnerWords, SystemTime)>, StoreError> {
    let decisions = tx.query(DECIDED, &[&goal.0]).await?;
    let messages: Vec<i64> = decisions.iter().filter_map(|d| d.get(1)).collect();
    let said: HashMap<i64, (OwnerWords, SystemTime)> = talk::owner_words(tx, &messages)
        .await?
        .into_iter()
        .map(|(id, said, at)| (id, (said, at)))
        .collect();
    let mut words: Vec<(SystemTime, Option<i64>, i64, OwnerWords)> = decisions
        .iter()
        .filter_map(|d| {
            let (message, question): (Option<i64>, Option<String>) = (d.get(1), d.get(2));
            let (mut said, at) = match message {
                Some(message) => said.get(&message)?.clone(),
                None => {
                    let answer: Option<String> = d.get(3);
                    let words = answer.unwrap_or_default();
                    (
                        OwnerWords {
                            words,
                            ..OwnerWords::default()
                        },
                        d.get(4),
                    )
                }
            };
            said.asked = said.asked.or(question);
            Some((at, message, d.get(0), said))
        })
        .collect();
    words.sort_unstable_by_key(|a| std::cmp::Reverse((a.0, a.1, a.2)));
    Ok(words
        .into_iter()
        .map(|(at, _, decision, said)| (decision, said, at))
        .collect())
}

pub(crate) async fn untold(
    tx: &Transaction<'_>,
    goal: &Goal,
    spent: bool,
    since: Option<SystemTime>,
) -> Result<bool, StoreError> {
    let (g, c) = goal_ids(goal);
    talk::has_untold(tx, &goal.agent, &g, &c, LIMITS.tries, spent, since).await
}

fn proven_lines(rows: &[(String, String, bool)]) -> Vec<String> {
    rows.iter()
        .map(|(m, t, u)| {
            if crate::goals::node_tools::reads_web(t, *u) {
                format!("{t} on {m}, reads the web")
            } else {
                format!("{t} on {m}")
            }
        })
        .collect()
}

fn push_opt(out: &mut String, prefix: &str, val: Option<&str>) {
    if let Some(v) = val {
        let _ = write!(out, "{prefix}{v}");
    }
}

struct Run {
    id: Uuid,
    line: String,
    files: Vec<String>,
}

fn run(row: &Row) -> Option<Run> {
    let attempt = row.get::<_, Option<i32>>(5)?;
    let state: &str = row.get(6);
    let (node, tool): (Option<&str>, Option<&str>) = (row.get(16), row.get(17));
    let line = format!("run {attempt}: {state}");
    let line = match (node, tool, state) {
        (Some(name), _, _) => format!("{line} on {name}"),
        (None, _, "queued") => line,
        (None, Some("subagent"), _) => format!("{line} (subagent, no node)"),
        (None, _, _) => format!("{line} (no node recorded)"),
    };
    let line = match row.get::<_, Option<&str>>(26) {
        Some(notes) => format!("{line}; notes: {notes}"),
        None => line,
    };
    let mut line = line;
    if state == "checking"
        && let Some(deadline) = row.get::<_, Option<SystemTime>>(30)
    {
        let until = chrono::DateTime::<chrono::Utc>::from(deadline)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        if row.get::<_, Option<&str>>(31) == Some("proven") {
            let _ = write!(line, "; verification passed, review until {until}");
        } else {
            let _ = write!(line, "; review until {until}");
        }
    }
    if row.get::<_, Option<&str>>(32) == Some("failed")
        && let Some(err) = row.get::<_, Option<&str>>(33)
    {
        let _ = write!(line, "; cleanup failed: {err}");
    }
    Some(Run {
        id: row.get(14),
        line,
        files: row.get::<_, Option<Vec<String>>>(15).unwrap_or_default(),
    })
}

pub(super) async fn run_facts(
    tx: &Transaction<'_>,
    goal: Uuid,
) -> Result<(Vec<String>, Vec<String>), StoreError> {
    let mut runs = Vec::new();
    let mut files = Vec::new();
    for row in tx.query(TASKS.as_str(), &[&goal, &None::<i32>]).await? {
        let Some(run) = run(&row) else { continue };
        let (n, title): (i32, &str) = (row.get(0), row.get(1));
        runs.push(format!("{n}. {title}, {}", run.line));
        for name in run.files {
            files.push(format!("{name}: open file:{}/{name}", run.id));
        }
    }
    Ok((runs, files))
}

/// The branch a run pushed as the Forge record has it. The runner pushes after the memo is written, so the memo may say
/// that the push is still to come.
fn pushed(row: &Row) -> Option<String> {
    let (head, link, now): (Option<&str>, Option<&str>, Option<&str>) =
        (row.get(22), row.get(23), row.get(24));
    let (head, link, now) = (head?, link?, now?);
    let mut line =
        format!("     Forge record after the memo: branch at {head}, pull request {link}");
    if now != head {
        let _ = write!(line, ", which is now at {now}");
    }
    push_opt(&mut line, ", checks: ", row.get(25));
    if let Some(detail) = row.get::<_, Option<&str>>(27)
        && let Ok(items) = serde_json::from_str::<Vec<goals::ChangedTest>>(detail)
        && !items.is_empty()
    {
        line.push_str(
            "\n     Changed tests (information only; a changed expectation is not assumed weaker):",
        );
        for item in goals::format_changed_tests(&items) {
            let _ = write!(line, "\n       {item}");
        }
    }
    Some(line)
}

fn task_item(rows: &[Row]) -> fit::Item {
    let row = &rows[0];
    let n: i32 = row.get(0);
    let (title, state, done_when, after): (&str, &str, &str, Vec<i32>) =
        (row.get(1), row.get(2), row.get(3), row.get(4));
    let mut line = if let Some(doer) = row.get::<_, Option<&str>>(10) {
        super::handoff::part_line(n, title, state, done_when, doer, row.get(12), row.get(11))
    } else {
        format!("{n}. {title} [{state}] done when: {done_when}")
    };
    for (i, a) in after.iter().enumerate() {
        let _ = write!(line, "{}{a}", if i == 0 { "; after " } else { ", " });
    }
    push_opt(&mut line, "; replaces task ", row.get(20));
    push_opt(&mut line, "; purpose: ", row.get(19));
    if row.get::<_, bool>(21) {
        line.push_str(
            "; planned before the target or method was corrected, so its proof does not count",
        );
    }
    if row.get::<_, bool>(28) {
        line.push_str("; rechecked at delivery");
    }
    if row.get::<_, bool>(34) {
        match row.get::<_, Option<&str>>(35) {
            Some(due) => {
                let _ = write!(line, "; due {due}");
            }
            None => line.push_str("; due unknown"),
        }
    }
    let short = format!("{n}. {} [{state}]", fit::clip(title));
    let mut lines = vec![line];
    for row in rows {
        let Some(run) = run(row) else { continue };
        let (verified_by, cause, result): (Option<&str>, &str, Option<&str>) =
            (row.get(7), row.get(8), row.get(9));
        let mut line = format!("   {}", run.line);
        push_opt(&mut line, " by ", verified_by);
        if !cause.is_empty() {
            let _ = write!(line, ": {cause}");
        }
        if row.get::<_, bool>(13) {
            line.push_str("; no machine can take it");
        }
        let result = result.unwrap_or_default();
        if verified_by.is_some()
            && let Some(g) = gist(result)
        {
            let _ = write!(line, ". {g}");
        }
        lines.push(line);
        if let Some(tokio_postgres::types::Json(check)) =
            row.get::<_, Option<tokio_postgres::types::Json<super::recheck::DeliveryCheck>>>(29)
        {
            lines.push(format!(
                "     delivery check: {}",
                super::recheck::format_line(&check)
            ));
        }
        lines.extend(pushed(row));
        for name in run.files {
            lines.push(format!("     open file:{}/{name}", run.id));
        }
    }
    (lines.join("\n"), short)
}

fn plan(rows: &[Row]) -> (Vec<fit::Item>, Vec<fit::Item>) {
    let tasks = rows
        .chunk_by(|a, b| a.get::<_, i32>(0) == b.get::<_, i32>(0))
        .map(task_item)
        .collect();
    let mut results = Vec::new();
    for row in rows {
        if row.get::<_, Option<&str>>(7).is_some() {
            continue;
        }
        let Some(result) = row.get::<_, Option<&str>>(9).filter(|s| !s.is_empty()) else {
            continue;
        };
        let (n, attempt): (i32, i32) = (row.get(0), row.get(5));
        let run = RunId(row.get(14));
        let at: SystemTime = row.get(18);
        let origin = format!("Task {n}, run {attempt}");
        let whole = run_result::quote(run, at, &origin, result);
        let short = fit::clip(&gist(result).unwrap_or_default());
        results.push((at, (whole, quoted::run_line(run.0, &origin, &short))));
    }
    results.sort_by_key(|(at, _)| *at);
    (tasks, results.into_iter().map(|(_, item)| item).collect())
}

pub(crate) async fn read_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<Option<String>, StoreError> {
    let rows = tx.query(TASKS.as_str(), &[&goal.0, &n]).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let (mut text, _) = task_item(&rows);
    let evidence = super::steps::evidence(tx, goal, n).await?;
    for row in rows {
        let attempt: Option<i32> = row.get(5);
        if let Some((attempt, started)) = attempt.and_then(|a| evidence.get(&a).map(|e| (a, e))) {
            let _ = write!(text, "\nRun {attempt} started from: {started}");
        }
        if let Some(result) = row.get::<_, Option<&str>>(9) {
            let attempt: i32 = row.get(5);
            let _ = write!(text, "\nRun {attempt}:\n{result}");
        }
    }
    Ok(Some(text))
}

fn gist(result: &str) -> Option<String> {
    RunResult::parse(result)
        .map(|r| r.stands)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            result
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        })
}

fn earlier_entry(entry: &talk::RecentEntry) -> Quoting {
    let (prefix, words) = if entry.role == "user" {
        ("- person: ", talk::words(&entry.content))
    } else {
        ("- you: ", entry.content.as_str())
    };
    // Only a forget leaves a message of the history without text.
    if entry.content.is_empty() {
        return Quoting {
            item: format!("{prefix}{FORGOTTEN}"),
            quotes: Vec::new(),
        };
    }
    Quoting::new(prefix, entry.message, words, None)
}

pub(crate) fn section(lines: &mut Vec<String>, heading: &str, items: Vec<String>) {
    if !items.is_empty() {
        lines.push(heading.to_owned());
        lines.extend(items);
    }
}

pub(crate) fn bullets(items: &[String]) -> Vec<String> {
    items.iter().map(|i| format!("- {i}")).collect()
}

pub(crate) fn section_bullets(lines: &mut Vec<String>, heading: &str, items: &[String]) {
    section(lines, heading, bullets(items));
}
