//! To-dos kept by an agent and answered by the person or resolved by the agent/core.

use std::collections::HashSet;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::{
    Content, Decision, GoalId, Kind, Origin, RunId, TaskId, TodoId, decision_add, emit, event,
    exec, exec_hit, exists, lock, lock_exec_event, query_col, query_map, query_opt_col,
    query_standing, touch,
};
use crate::outgoing::{self, Attention, NewOutgoing, OutgoingError, OutgoingSync};
use crate::permissions::ask::todo::{Key, Kind as QuestionKind, prefix as question_prefix};
use crate::permissions::floor::Code;
use crate::store::{AgentId, StoreError, Transaction};

/// A question that is the same decision (`$13`) as one on hold opens on hold too (lina#607).
const OPEN: &str = "INSERT INTO goals.todos (todo_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           once_key, options, due, judgement, same_as, opened_by, shown_at, on_hold_since)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM goals.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9,
            $10, $11::text::date, $12, $13, $14, CASE WHEN $15 THEN NULL ELSE now() END,
            CASE WHEN NOT $12 AND $7 <> '' THEN (SELECT min(other.on_hold_since) FROM goals.todos other
                WHERE other.keeper = $2 AND other.state = 'open' AND coalesce(other.same_as, other.todo_id) = $13) END)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";
const APPROVAL: &str = "UPDATE goals.todos SET approval = $2 WHERE todo_id = $1";
/// An open clarification card of the conversation is shown (`$1` its question prefix); a secret's card is not one, nor
/// is one on hold, which would keep every later question back.
const CARD_OPEN: &str = "SELECT EXISTS (SELECT FROM goals.todos WHERE state = 'open' AND shown_at IS NOT NULL
    AND on_hold_since IS NULL
    AND starts_with(once_key, $1 || 'clarify:') AND split_part(substr(once_key, length($1) + 9), ':', 2) = '')";
const NEXT_HELD: &str = "UPDATE goals.todos SET shown_at = now() WHERE todo_id = (
        SELECT todo_id FROM goals.todos WHERE state = 'open' AND shown_at IS NULL
            AND starts_with(once_key, $1 || 'clarify:')
        ORDER BY created_at, todo_id LIMIT 1)
    RETURNING todo_id, recommend";
const OPEN_HERE: &str = "SELECT todo_id, once_key, options, recommend, shown_at IS NOT NULL, what, keeper, on_hold_since IS NOT NULL
    FROM goals.todos WHERE state = 'open' AND starts_with(once_key, $1) ORDER BY created_at, todo_id";

macro_rules! due {
    () => {
        "WITH newest AS (SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1),
        rule AS (
            SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint FROM newest), 5) AS ceiling,
                   coalesce((SELECT settings #> '{todos,times}' FROM newest), '[\"09:00\", \"18:00\"]') AS times,
                   $1::timestamptz AT TIME ZONE $2 AS local),
        slot AS (
            SELECT (rule.local::date + max(t.clock::time)) AT TIME ZONE $2 AS at
            FROM rule, jsonb_array_elements_text(rule.times) AS t(clock)
            WHERE t.clock::time <= rule.local::time
            GROUP BY rule.local),
        room AS (
            SELECT greatest(rule.ceiling - count(w.todo_id), 0) AS n
            FROM rule LEFT JOIN goals.todos w
                ON w.at_set_time AND (w.shown_at AT TIME ZONE $2)::date = rule.local::date
            GROUP BY rule.ceiling),
        due AS (
            SELECT w.todo_id, w.keeper, w.created_at FROM goals.todos w JOIN slot ON w.created_at <= slot.at
            WHERE w.state = 'open' AND w.shown_at IS NULL AND NOT starts_with(coalesce(w.once_key, ''), 'question:')
            ORDER BY w.created_at, w.todo_id
            LIMIT (SELECT n FROM room)) "
    };
}

const DUE_HELD: &str = concat!(
    due!(),
    "SELECT todo_id, keeper FROM due ORDER BY created_at, todo_id"
);
const SHOW: &str = concat!(
    due!(),
    "UPDATE goals.todos SET shown_at = $1, at_set_time = true WHERE todo_id = $3 AND todo_id IN (SELECT todo_id FROM due)"
);

macro_rules! busy {
    ($goal:literal, $task:literal) => {
        concat!(
            "(EXISTS (SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
                     WHERE t.goal_id = ", $goal, " AND r.state IN ('queued', 'running', 'checking'))
              OR EXISTS (SELECT FROM goals.tasks t
                     WHERE t.goal_id = ", $goal, " AND t.task_id IS DISTINCT FROM ", $task,
            " AND t.state = 'planned' AND goals.step_ready(t.task_id))
              OR EXISTS (SELECT FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'open'
                     WHERE t.goal_id = ", $goal, " AND t.state = 'planned'))"
        )
    };
}

const BUSY: &str = concat!("SELECT ", busy!("$1", "$2::uuid"));
const IDLE: &str = concat!(
    "SELECT held.todo_id, held.keeper FROM goals.todos held
    WHERE held.state = 'open' AND held.shown_at IS NULL AND held.goal_id IS NOT NULL AND NOT ",
    busy!("held.goal_id", "NULL::uuid"),
    " ORDER BY held.created_at, held.todo_id"
);
const RELEASE: &str = "UPDATE goals.todos SET shown_at = now() WHERE todo_id = $1 AND state = 'open' AND shown_at IS NULL";
/// Core-raised to-dos touch `changed_at` without resetting `wake_tries`, so no-op wakes still count as stuck.
const RAISED: &str = concat!(
    "UPDATE goals.goals SET ",
    changed_at!(),
    " WHERE goal_id = $1"
);
const LINE: &str = "UPDATE goals.todos SET line = $2 WHERE todo_id = $1";
const ASSIGN: &str = "UPDATE goals.todos SET assigned_agent = $2 WHERE todo_id = $1 AND assigned_agent IS DISTINCT FROM $2";
const PREPARE: &str = "UPDATE goals.todos
    SET prepared = jsonb_build_object('line', $3::text, 'file', $4::jsonb, 'needs', $5::text, 'by', $2::text,
                                      'at', floor(extract(epoch FROM now()))::bigint)
    WHERE todo_id = $1 AND assigned_agent = $2 AND state = 'open'";
// A person's answer can start waiting for the events lock before the turn that misses it
// gets its timestamp. Stamp the answer under the lock so the driver sees it as newer.
const CLOSE: &str = "UPDATE goals.todos SET state = 'done', answer = $2, note = $4, ended_by = $3, answer_source = $5, on_hold_since = NULL,
        state_at = CASE WHEN $3 = 'person' THEN clock_timestamp() ELSE now() END
    WHERE todo_id = $1 AND state = 'open'
        AND (NOT starts_with(coalesce(once_key, ''), 'spend:') OR ($3 = 'person' AND public.lina_current_agent() IS NULL))
        AND (NOT starts_with(coalesce(once_key, ''), 'connection:') OR $3 = 'core')
        AND (NOT starts_with(coalesce(once_key, ''), 'resume:') OR $3 = 'core' OR ($3 = 'person' AND public.lina_current_agent() IS NULL))
    RETURNING goal_id, what, judgement, once_key, created_at, state_at";
const ONCE_KEY: &str = "SELECT once_key FROM goals.todos WHERE todo_id = $1";
const WAIT: &str = "UPDATE goals.todos SET auto_at = $2 WHERE todo_id = $1 AND state = 'open' AND on_hold_since IS NULL";
/// Puts on hold a question that goes ahead by itself: one with a wait, one that went ahead in its goal's session, or a
/// conversation's clarification. An approval, a judgement and a matching of accounts wait for the person anyway.
const HOLD: &str = "UPDATE goals.todos SET on_hold_since = now(), auto_at = NULL
    WHERE todo_id = $1 AND state = 'open' AND shown_at IS NOT NULL AND recommend <> '' AND NOT judgement
        AND (auto_at IS NOT NULL OR goals.went_ahead(todo_id) OR once_key ~ '^question:[^:]+:clarify:[^:]+$')";
const LIFT: &str = "UPDATE goals.todos SET on_hold_since = NULL WHERE todo_id = $1";
const HOLD_ROW: &str =
    "SELECT state = 'open', on_hold_since IS NOT NULL, goal_id, once_key, recommend
    FROM goals.todos WHERE todo_id = $1";
const AHEAD: &str = "SELECT goals.went_ahead($1)";
const DUE_DEFAULT: &str =
    "SELECT todo_id FROM goals.todos WHERE state = 'open' AND auto_at <= $1 AND NOT judgement
        AND NOT EXISTS (SELECT FROM goals.todo_evidence e WHERE e.todo_id = goals.todos.todo_id)
        AND NOT EXISTS (SELECT FROM goals.goals g WHERE g.goal_id = goals.todos.goal_id AND g.state = 'open' AND g.limit_until > now())
    ORDER BY auto_at, todo_id";
/// The answer by default: the recommendation, the person's own word nowhere in it. With a time ($2), only a question
/// still due then, and never one that already went ahead in its goal's session. Never one with evidence: only the person
/// ends it (lina#56), so it is not due either. Never a judgement: silence does not settle one (lina#114). Never one on
/// hold (lina#607).
const DEFAULTED: &str =
    "UPDATE goals.todos SET state = 'done', answer = recommend, ended_by = 'core', state_at = now()
    WHERE todo_id = $1 AND state = 'open' AND recommend <> '' AND NOT judgement AND on_hold_since IS NULL
        AND ($2::timestamptz IS NULL OR auto_at <= $2) AND NOT goals.went_ahead(todo_id)
        AND NOT EXISTS (SELECT FROM goals.todo_evidence e WHERE e.todo_id = goals.todos.todo_id)
    RETURNING goal_id, what, recommend, once_key, created_at, state_at";
const WENT_AHEAD: &str =
    "SELECT recommend FROM goals.decisions d JOIN goals.todos w USING (todo_id)
    WHERE d.todo_id = $1 AND d.origin = 'default' ORDER BY d.decision_id DESC LIMIT 1";
/// The same question was asked again since and has its own open card, which is the one to answer.
macro_rules! asked_again {
    ($row:literal) => {
        concat!(
            "EXISTS (SELECT FROM goals.todos other WHERE other.once_key = ",
            $row,
            "once_key AND other.state = 'open')"
        )
    };
}
pub(super) use asked_again;
/// The earlier cards of the same question that went ahead: whether they take an answer depends on this one.
const EARLIER: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND todo_id <> $2
    AND state = 'done' AND ended_by = 'core' AND answer = recommend AND recommend <> ''";
/// The person ended the to-do and may take that back. Item reads and the reopening both ask here. A task asks for one
/// write at a time (lina#403), so a write card is not reopened beside another pending write.
macro_rules! reopenable {
    ($row:literal) => {
        concat!(
            "(",
            $row,
            "state = 'done' AND ",
            $row,
            "ended_by = 'person'
                AND NOT starts_with(coalesce(",
            $row,
            "once_key, ''), 'spend:')
                AND NOT starts_with(coalesce(",
            $row,
            "once_key, ''), 'resume:')
                AND NOT starts_with(coalesce(",
            $row,
            "once_key, ''), 'intake:routine_proposal:')
                AND ",
            $row,
            "approval->>'code' IS DISTINCT FROM 'mcp_connect'
                AND NOT ",
            $crate::goals::todo::asked_again!($row),
            "
                AND NOT ",
            $crate::permissions::write_grant::reopen_held!($row),
            ")"
        )
    };
}
pub(super) use reopenable;
const REOPEN: &str = concat!("UPDATE goals.todos SET state = 'open', answer = NULL, note = NULL, ended_by = NULL, answer_source = NULL, auto_at = NULL, state_at = now()
    WHERE todo_id = $1 AND ", reopenable!("goals.todos."), "
    RETURNING goal_id, CASE WHEN once_key LIKE 'question:%:approval:%' OR once_key LIKE 'outward:%' THEN keeper END, once_key, what");
const ROW: &str = "SELECT state FROM goals.todos WHERE todo_id = $1";
const PLANNED: &str = "SELECT EXISTS (SELECT FROM goals.todos w JOIN goals.tasks t USING (task_id)
    WHERE w.todo_id = $1 AND t.state = 'planned')";
/// A question that loses its recommendation loses its wait too. Only a judgement ends its hold (lina#607): the agent could
/// otherwise drop the recommendation, ask again with one, and go ahead against the person's word.
const REVISE: &str = "UPDATE goals.todos SET what = $2, why = $3, recommend = $4, material = $5, options = $6,
        auto_at = CASE WHEN $4 = '' THEN NULL ELSE auto_at END,
        on_hold_since = CASE WHEN $4 = '' AND judgement THEN NULL ELSE on_hold_since END, state = 'open', answer = NULL, note = NULL, ended_by = NULL, answer_source = NULL, state_at = now()
    WHERE todo_id = $1 RETURNING goal_id, keeper, to_char(due, 'YYYY-MM-DD'), on_hold_since IS NOT NULL";
/// A card that asks for a write outside a task's folder (lina#403) holds an approval and is never asked again in place.
const ASKED: &str = "SELECT todo_id, judgement FROM goals.todos
    WHERE keeper = $1 AND what = $3 AND once_key IS NULL AND opened_by = 'agent' AND approval IS NULL
        AND (goal_id IS NULL OR $2::uuid IS NULL OR goal_id = $2)
        AND (task_id IS NULL OR $4::uuid IS NULL OR task_id = $4)
        AND (state = 'open' OR ended_by = 'agent' AND answer IS NULL)
    ORDER BY state = 'open' DESC, state_at DESC, todo_id LIMIT 1";
const DUE: &str = "UPDATE goals.todos SET due = coalesce($2::text::date, due) WHERE todo_id = $1";
/// The core ended the to-do on its recommendation, so the person's answer still replaces that. Item reads and the
/// answer both ask here.
macro_rules! defaulted {
    ($row:literal) => {
        concat!(
            "(coalesce(",
            $row,
            "state = 'done' AND ",
            $row,
            "ended_by = 'core' AND ",
            $row,
            "answer = ",
            $row,
            "recommend AND ",
            $row,
            "recommend <> '', false) AND NOT ",
            $crate::goals::todo::asked_again!($row),
            ")"
        )
    };
}
pub(super) use defaulted;
/// The to-do asks for an approval, so only the person's own choice of one of its options ends it, from an owner device
/// (`AnswerGate`). The key alone says so too, also when no approval is set on the card.
macro_rules! approval {
    ($row:literal) => {
        concat!(
            "(",
            $row,
            "approval IS NOT NULL OR coalesce(",
            $row,
            "once_key LIKE ANY (ARRAY['question:%:approval:%', 'outward:%']), false))"
        )
    };
}
pub(super) use approval;
/// Read the clock after acquiring the card. A wait for the row can outlast the request.
const STATE: &str = concat!("WITH card AS MATERIALIZED (
        SELECT state, options, recommend, goal_id, judgement, ended_by, answer, once_key,
            ", approval!(""), " AS is_approval, approval #> '{data,valid_until}' AS deadline
        FROM goals.todos WHERE todo_id = $1 FOR UPDATE
    ) SELECT state, options, recommend, goal_id, judgement, ", defaulted!("card."), ",
        is_approval,
        CASE WHEN deadline IS NULL THEN false
             WHEN jsonb_typeof(deadline) = 'number' THEN deadline::numeric <= extract(epoch FROM clock_timestamp())
             ELSE true END,
        starts_with(coalesce(once_key, ''), 'connection:'), once_key
    FROM card");
/// A question that went ahead by default stays answerable on its card: the answer reopens it to end it again. Runs on
/// the row that `STATE` locked and read as defaulted.
const UNDEFAULT: &str =
    "UPDATE goals.todos SET state = 'open', answer = NULL, ended_by = NULL, state_at = now()
    WHERE todo_id = $1";
const NO_WAIT: &str = "UPDATE goals.todos SET auto_at = NULL WHERE todo_id = $1";
const CORRECTED: &str = "UPDATE goals.todos SET note = $2 WHERE todo_id = $1 AND goal_id IS NULL";
const IS_ITEM: &str = "SELECT EXISTS (SELECT FROM goals.items WHERE item_id = $1)";
const RECOMMENDED: &str = concat!(
    "SELECT todo_id, recommend FROM goals.todos
    WHERE goal_id = $1 AND todo_id <> $2 AND state = 'open' AND recommend <> '' AND NOT judgement AND on_hold_since IS NULL AND NOT ",
    approval!(""),
    " ORDER BY created_at, todo_id"
);
const HELD: &str = "SELECT w.todo_id, w.what, w.goal_id, g.title, t.n
    FROM goals.todos w LEFT JOIN goals.goals g ON g.goal_id = w.goal_id LEFT JOIN goals.tasks t ON t.task_id = w.task_id
    WHERE w.keeper = $1 AND w.state = 'open' AND w.once_key IS NULL AND w.opened_by = 'agent'
        AND cardinality(w.options) > 0 AND w.options @> $2 AND w.options <@ $2
    ORDER BY w.created_at, w.todo_id";
const SAME: &str = "SELECT goal_id, task_id, coalesce(same_as, todo_id), judgement, what, why, material, recommend <> '' FROM goals.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'open' AND once_key IS NULL AND opened_by = 'agent'
        AND approval IS NULL AND cardinality(options) > 0 AND options @> $3 AND options <@ $3";
const ADOPT: &str = "UPDATE goals.todos
    SET goal_id = coalesce(goal_id, $2), task_id = coalesce(task_id, $3), judgement = judgement OR $4
    WHERE todo_id = $1
        AND (goal_id IS NULL AND $2::uuid IS NOT NULL OR task_id IS NULL AND $3::uuid IS NOT NULL
             OR NOT judgement AND $4)
    RETURNING goal_id";
const GROUP: &str =
    "SELECT other.todo_id FROM goals.todos other JOIN goals.todos todo ON todo.todo_id = $1
    WHERE other.todo_id <> todo.todo_id AND other.keeper = todo.keeper AND other.state = 'open'
        AND coalesce(other.same_as, other.todo_id) = coalesce(todo.same_as, todo.todo_id)
        AND NOT ((other.judgement OR other.on_hold_since IS NOT NULL) AND $2)
    ORDER BY other.created_at, other.todo_id";

#[derive(Clone, Copy, Debug)]
pub struct NewTodo<'a> {
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    pub once_key: Option<&'a str>,
    pub options: &'a [String],
    pub due: Option<NaiveDate>,
    pub judgement: bool,
    pub held: bool,
    pub opened_by: OpenedBy,
}

#[derive(Clone, Copy, Debug)]
pub struct Prepared<'a> {
    pub line: &'a str,
    pub file: Option<(RunId, &'a str)>,
    pub needs: Option<&'a str>,
}

#[derive(Clone, Copy, Debug)]
pub struct Revision<'a> {
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    pub options: &'a [String],
}

#[derive(Clone, Copy, Debug)]
pub enum Answer<'a> {
    Option(&'a str),
    Text(&'a str),
    Rest,
}

/// Why a question goes ahead on its recommendation (crate::goals::todo_default).
#[derive(Debug, Clone, Copy)]
pub enum Ending {
    /// The person's next message did not answer it.
    Heard,
    /// Its wait was over at this time.
    Due(DateTime<Utc>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    Ended(Vec<TodoId>),
    Unknown,
    NotOpen,
    NotAnOption,
    NoRecommendation,
    Judgement,
    NotEndable,
    /// A goal step waits for a connection, and only the agent's own read ends that.
    WaitsForRead,
    Refused(String),
}

#[derive(Debug)]
pub struct Held {
    pub todo: TodoId,
    pub what: String,
    pub goal: Option<(GoalId, String)>,
    pub task: Option<i32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Same {
    Merged(TodoId),
    Opened(TodoId),
    NotHeld,
}

str_enum!(pub enum OpenedBy [Clone, Copy, Debug, PartialEq, Eq] { Person => "person", Agent => "agent" });

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndedBy {
    Person,
    Agent(Source),
    Core,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    ThisTurn(i64),
    Earlier,
    Evidence,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::ThisTurn(_) => "this_turn",
            Self::Earlier => "earlier",
            Self::Evidence => "evidence",
        }
    }
}

impl EndedBy {
    fn as_str(self) -> &'static str {
        match self {
            EndedBy::Person => "person",
            EndedBy::Agent(_) => "agent",
            EndedBy::Core => "core",
        }
    }

    fn source(self) -> Option<&'static str> {
        match self {
            EndedBy::Agent(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn decides(self) -> Option<(Origin, Option<i64>)> {
        match self {
            EndedBy::Person => Some((Origin::Person, None)),
            EndedBy::Agent(Source::ThisTurn(word)) => Some((Origin::Person, Some(word))),
            EndedBy::Agent(_) => Some((Origin::Agent, None)),
            EndedBy::Core => None,
        }
    }
}

/// Makes a to-do an approval card for the act `code` names, with what else the card shows in `approval`.
pub async fn todo_approval(
    tx: &Transaction<'_>,
    todo: TodoId,
    code: Code,
    approval: &Value,
) -> Result<(), StoreError> {
    let mut approval = approval.clone();
    approval["code"] = code.as_str().into();
    store_approval(tx, todo, &approval).await
}

/// Stores what the card asks for. Every approval has a `revision`, the one an answer names to show it was made on this
/// content: the given one, else the digest of its data, else a hash of the whole request.
pub(super) async fn store_approval(
    tx: &Transaction<'_>,
    todo: TodoId,
    approval: &Value,
) -> Result<(), StoreError> {
    let mut approval = approval.clone();
    if approval["revision"].as_str().is_none_or(str::is_empty) {
        let digest = approval.pointer("/data/digest").and_then(Value::as_str);
        let revision = digest.map_or_else(
            || crate::permissions::ask::todo::content_version("approval", &approval),
            str::to_owned,
        );
        approval["revision"] = json!(revision);
    }
    exec(tx, APPROVAL, &[&todo.0, &approval]).await?;
    outgoing::mark_todo_approval(tx, todo.0).await?;
    Ok(())
}

pub struct QuestionCard<'a> {
    pub prefix: &'a str,
    pub once_key: &'a str,
    pub what: &'a str,
    pub why: &'a str,
    pub options: &'a [String],
    pub recommend: &'a str,
    pub judgement: bool,
    /// As [`crate::permissions::ask::todo::Todo`] makes it from an approval question, which always has a code.
    pub approval: Option<&'a Value>,
    pub asking: bool,
    pub secret: bool,
}

pub struct OpenQuestion {
    pub todo: TodoId,
    pub once_key: String,
    pub options: Vec<String>,
    pub recommend: String,
    pub shown: bool,
    pub what: String,
    pub keeper: AgentId,
    pub on_hold: bool,
}

pub async fn open_questions(
    tx: &Transaction<'_>,
    prefix: &str,
) -> Result<Vec<OpenQuestion>, StoreError> {
    query_map(tx, OPEN_HERE, &[&prefix], |row| OpenQuestion {
        todo: TodoId(row.get(0)),
        once_key: row.get(1),
        options: row.get(2),
        recommend: row.get(3),
        shown: row.get(4),
        what: row.get(5),
        keeper: AgentId::new(row.get::<_, &str>(6)),
        on_hold: row.get(7),
    })
    .await
}

/// Opens a conversation question or approval card, returning its id only when it should be shown now (not held).
pub async fn question_open(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    card: QuestionCard<'_>,
) -> Result<Option<TodoId>, StoreError> {
    // Under the goals lock, so a question asked at the same time sees this one's card (todo_open).
    lock(tx).await?;
    let held = card.asking && query_col(tx, CARD_OPEN, &[&card.prefix]).await?;
    let new = NewTodo {
        goal: None,
        task: None,
        what: card.what,
        why: card.why,
        recommend: card.recommend,
        material: "",
        once_key: Some(card.once_key),
        options: card.options,
        due: None,
        judgement: card.judgement,
        held,
        opened_by: OpenedBy::Agent,
    };
    let Some(todo) = todo_open(tx, keeper, new).await? else {
        return Ok(None);
    };
    if let Some(approval) = card.approval {
        store_approval(tx, todo, approval).await?;
    }
    if held {
        return Ok(None);
    }
    // Outside the gate the question goes ahead on its recommendation when nobody answers in time (lina#112).
    if card.approval.is_none() && !card.secret && !card.recommend.is_empty() {
        todo_wait(tx, todo, SystemTime::now() + question_wait()).await?;
    }
    Ok(Some(todo))
}

async fn record_question_answer(
    tx: &Transaction<'_>,
    once_key: &str,
    made: SystemTime,
    ended: SystemTime,
    answer: &str,
) -> Result<(), StoreError> {
    if let Some(Key::Question {
        conversation,
        content_version,
        secret,
        ..
    }) = Key::parse(once_key)
    {
        let stored = secret.is_none().then_some(answer);
        crate::talk::goals::question_answered(
            tx,
            conversation,
            &content_version,
            stored,
            made,
            ended,
        )
        .await?;
    }
    Ok(())
}

/// Once a clarification card of a conversation ends, shows the question held behind it, if any, and starts its wait
/// (lina#112: one question card at a time, and its wait counts from when it is shown).
async fn show_next(tx: &Transaction<'_>, once_key: &str) -> Result<(), StoreError> {
    let Some(Key::Question {
        kind: QuestionKind::Clarify,
        conversation,
        secret: None,
        ..
    }) = Key::parse(once_key)
    else {
        return Ok(());
    };
    let questions = question_prefix(conversation);
    if query_col(tx, CARD_OPEN, &[&questions]).await? {
        return Ok(());
    }
    let Some(row) = tx.query_opt(NEXT_HELD, &[&questions]).await? else {
        return Ok(());
    };
    let (todo, recommend): (Uuid, String) = (row.get(0), row.get(1));
    if !recommend.is_empty() {
        todo_wait(tx, TodoId(todo), SystemTime::now() + question_wait()).await?;
    }
    crate::talk::goals::point_card(tx, conversation, todo, None).await?;
    Ok(())
}

pub async fn todo_open(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    insert(tx, keeper, new, None).await
}

/// A card opened or ended. An earlier card of the same question changes with it, so it is told too.
async fn card_event(tx: &Transaction<'_>, todo: TodoId) -> Result<(), StoreError> {
    event(tx, Kind::Todo, todo.0).await?;
    let Some(once_key) = query_col::<Option<String>>(tx, ONCE_KEY, &[&todo.0]).await? else {
        return Ok(());
    };
    for earlier in query_map(tx, EARLIER, &[&once_key, &todo.0], |r| r.get::<_, Uuid>(0)).await? {
        event(tx, Kind::Todo, earlier).await?;
    }
    Ok(())
}

async fn insert(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
    same_as: Option<TodoId>,
) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let todo = TodoId(Uuid::new_v4());
    let (goal, task, due, same) = (
        new.goal.map(|g| g.0),
        new.task.map(|t| t.0),
        new.due.map(|d| d.to_string()),
        same_as.map(|r| r.0),
    );
    let Some(goal) = tx
        .query_opt(
            OPEN,
            &[
                &todo.0,
                &keeper.as_str(),
                &goal,
                &task,
                &new.what,
                &new.why,
                &new.recommend,
                &new.material,
                &new.once_key,
                &new.options,
                &due,
                &new.judgement,
                &same,
                &new.opened_by.as_str(),
                &new.held,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    card_event(tx, todo).await?;
    if new.opened_by == OpenedBy::Agent {
        let todo_str = todo.0.to_string();
        let once_key = format!("todo:{todo_str}");
        let zone = super::drive::zone_in_tx(tx, keeper).await?;
        let due_at = due_end_of_day(new.due, &zone);
        let (purpose, attention) = outgoing_attention(new.what, new.options, new.recommend);
        let res = outgoing::record(
            tx,
            NewOutgoing {
                agent: keeper.as_str(),
                kind: outgoing::Kind::Question,
                purpose: Some(purpose),
                item_kind: Some("todo"),
                item_id: Some(&todo_str),
                title: new.what,
                body: new.why,
                attention,
                due_at,
                deliver_after: None,
                once_key: Some(&once_key),
                blocking: !new.held || new.judgement || new.goal.is_some(),
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            outgoing::now_utc(),
            &zone,
        )
        .await;
        if let Err(OutgoingError::Store(err)) = res {
            return Err(err);
        }
    }
    match (goal.get::<_, Option<Uuid>>(0), new.once_key) {
        (Some(goal), None) => touch(tx, GoalId(goal)).await?,
        (Some(goal), Some(_)) => exec(tx, RAISED, &[&goal]).await?,
        (None, _) => {}
    }
    Ok(Some(todo))
}

fn kept_row(row: &Row) -> (TodoId, AgentId) {
    (TodoId(row.get(0)), AgentId::new(row.get::<_, String>(1)))
}

pub async fn todos_due(
    tx: &Transaction<'_>,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    query_map(tx, DUE_HELD, &[&SystemTime::from(at), &zone], kept_row).await
}

/// Which of `todos` are open and still held back, so that the person does not see them yet.
pub(crate) async fn todos_hidden(
    tx: &Transaction<'_>,
    todos: &[&str],
) -> Result<HashSet<String>, StoreError> {
    let sql = "SELECT todo_id::text FROM goals.todos
        WHERE state = 'open' AND shown_at IS NULL AND todo_id::text = ANY($1)";
    let hidden = query_map(tx, sql, &[&todos], |row| row.get(0)).await?;
    Ok(hidden.into_iter().collect())
}

/// Which of `todos` are over: answered, withdrawn or closed, by any path.
pub(crate) async fn todos_closed(
    tx: &Transaction<'_>,
    todos: &[String],
) -> Result<Vec<String>, StoreError> {
    let sql = "SELECT todo_id::text FROM goals.todos
        WHERE state <> 'open' AND todo_id::text = ANY($1)";
    query_map(tx, sql, &[&todos], |row| row.get(0)).await
}

pub async fn todos_idle(tx: &Transaction<'_>) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    let rows = query_standing(tx, IDLE, &[]).await?;
    Ok(rows.iter().map(kept_row).collect())
}

pub async fn goal_busy(
    tx: &Transaction<'_>,
    goal: GoalId,
    task: Option<TaskId>,
) -> Result<bool, StoreError> {
    query_col(tx, BUSY, &[&goal.0, &task.map(|t| t.0)]).await
}

pub(crate) async fn todo_lock_reply(
    tx: &Transaction<'_>,
    todo: TodoId,
    keeper: &AgentId,
    question_prefix: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let sql = "SELECT FROM goals.todos WHERE todo_id = $1 AND keeper = $2
        AND state = 'open' AND shown_at IS NOT NULL AND approval IS NULL
        AND starts_with(once_key, $3)";
    exists(tx, sql, &[&todo.0, &keeper.as_str(), &question_prefix]).await
}

pub async fn todo_show(
    tx: &Transaction<'_>,
    todo: TodoId,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(
        tx,
        SHOW,
        &[&SystemTime::from(at), &zone, &todo.0],
        Kind::Todo,
        todo.0,
    )
    .await
}

pub async fn todo_release(tx: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    lock_exec_event(tx, RELEASE, &[&todo.0], Kind::Todo, todo.0).await
}

pub async fn todo_held(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    options: &[String],
) -> Result<Vec<Held>, StoreError> {
    if options.is_empty() {
        return Ok(Vec::new());
    }
    // Lock so a following open in this transaction sees any concurrent session's open.
    lock(tx).await?;
    query_map(tx, HELD, &[&keeper.as_str(), &options], |row| Held {
        todo: TodoId(row.get(0)),
        what: row.get(1),
        goal: row
            .get::<_, Option<Uuid>>(2)
            .map(|g| (GoalId(g), row.get(3))),
        task: row.get(4),
    })
    .await
}

pub async fn todo_same(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    same_as: TodoId,
    new: NewTodo<'_>,
) -> Result<Same, StoreError> {
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(SAME, &[&same_as.0, &keeper.as_str(), &new.options])
        .await?
    else {
        return Ok(Same::NotHeld);
    };
    let (goal, task) = (new.goal.map(|g| g.0), new.task.map(|t| t.0));
    let agrees = |held: Option<Uuid>, named: Option<Uuid>| {
        held.is_none() || named.is_none() || held == named
    };
    if !(agrees(row.get(0), goal) && agrees(row.get(1), task)) {
        let opened = insert(tx, keeper, new, Some(TodoId(row.get(2)))).await?;
        return Ok(Same::Opened(
            opened.expect("a to-do with no once key always opens"),
        ));
    }
    if let Some(goal) =
        query_opt_col(tx, ADOPT, &[&same_as.0, &goal, &task, &new.judgement]).await?
    {
        emit(tx, Kind::Todo, same_as.0, goal).await?;
    }
    // A question merged into a judgement loses its recommendation, its wait, its hold and the recommended choice of its
    // push (lina#114): a judgement waits for the person's own answer. So does an older judgement that still carries one,
    // whatever is merged into it (lina#2033).
    let (kept_judgement, recommends): (bool, bool) = (row.get(3), row.get(7));
    if new.judgement && !kept_judgement || kept_judgement && recommends {
        let revision = Revision {
            what: row.get(4),
            why: row.get(5),
            recommend: "",
            material: row.get(6),
            options: new.options,
        };
        revise_with_outgoing(tx, same_as, revision, false, false).await?;
    }
    Ok(Same::Merged(same_as))
}

pub async fn todo_line(tx: &Transaction<'_>, todo: TodoId, line: &str) -> Result<bool, StoreError> {
    lock_exec_event(tx, LINE, &[&todo.0, &line], Kind::Todo, todo.0).await
}

/// Names the agent that prepares `todo`. The keeper stays the agent that asked, and a record already written stays
/// with its `by`.
pub async fn todo_assign(
    tx: &Transaction<'_>,
    todo: TodoId,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    lock_exec_event(tx, ASSIGN, &[&todo.0, &agent.as_str()], Kind::Todo, todo.0).await
}

/// Writes the record of an open to-do assigned to `by`, replacing the earlier one. It only appends the event: the
/// to-do stays as it was (held, shown or not) and its goal is not marked changed, so nobody is woken or pushed.
pub async fn todo_prepare(
    tx: &Transaction<'_>,
    todo: TodoId,
    by: &AgentId,
    prepared: Prepared<'_>,
) -> Result<bool, StoreError> {
    let file = prepared
        .file
        .map(|(run, name)| serde_json::json!({"run": run.0, "name": name}));
    lock_exec_event(
        tx,
        PREPARE,
        &[
            &todo.0,
            &by.as_str(),
            &prepared.line,
            &file,
            &prepared.needs,
        ],
        Kind::Todo,
        todo.0,
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reopened {
    Open,
    Unknown,
    Refused,
}

pub async fn todo_reopen(tx: &Transaction<'_>, todo: TodoId) -> Result<Reopened, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(REOPEN, &[&todo.0]).await? else {
        return Ok(if exists(tx, ROW, &[&todo.0]).await? {
            Reopened::Refused
        } else {
            Reopened::Unknown
        });
    };
    crate::permissions::write_grant::reopened(tx, todo.0).await?;
    if let Some(keeper) = row.get::<_, Option<String>>(1) {
        crate::store::within(tx, &AgentId::new(keeper), async || {
            crate::permissions::ask::grant::reopened(tx, todo.0, row.get(2), row.get(3)).await
        })
        .await?;
    }
    outgoing::reopen_for_item(tx, "todo", &todo.0.to_string()).await?;
    card_event(tx, todo).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(tx, GoalId(goal)).await?;
    }
    Ok(Reopened::Open)
}

enum CloseOutcome {
    Closed,
    NotOpen,
    Refused(String),
}

/// Closes an open to-do. Secret question answers are never stored; goal decisions keep the agent's line beside any
/// stored person words so a person's sentence alone never stands as an agent decision.
pub async fn todo_close(
    tx: &Transaction<'_>,
    todo: TodoId,
    answer: Option<&str>,
    ended_by: EndedBy,
    note: Option<&str>,
) -> Result<bool, StoreError> {
    Ok(matches!(
        close_checked(tx, todo, answer, ended_by, note).await?,
        CloseOutcome::Closed
    ))
}

async fn close_checked(
    tx: &Transaction<'_>,
    todo: TodoId,
    answer: Option<&str>,
    ended_by: EndedBy,
    note: Option<&str>,
) -> Result<CloseOutcome, StoreError> {
    lock(tx).await?;
    let once_key = query_opt_col::<Option<String>>(tx, ONCE_KEY, &[&todo.0])
        .await?
        .flatten();
    let secret = once_key
        .as_deref()
        .and_then(crate::permissions::ask::todo::secret)
        .is_some();
    let stored = answer.filter(|_| !secret);
    let is_routine_proposal = matches!(ended_by, EndedBy::Person)
        && once_key
            .as_deref()
            .is_some_and(|k| k.starts_with(crate::intake::ROUTINE_PROPOSAL_ONCE_PREFIX));
    if is_routine_proposal {
        tx.batch_execute("SAVEPOINT todo_close_settle").await?;
    }
    let Some(row) = tx
        .query_opt(
            CLOSE,
            &[
                &todo.0,
                &stored,
                &ended_by.as_str(),
                &note,
                &ended_by.source(),
            ],
        )
        .await?
    else {
        if is_routine_proposal {
            tx.batch_execute("RELEASE SAVEPOINT todo_close_settle")
                .await?;
        }
        return Ok(CloseOutcome::NotOpen);
    };
    card_event(tx, todo).await?;
    outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
    // A write the card asks for (lina#403) is allowed only by the person's own approve, while its task is planned.
    let approved = matches!(ended_by, EndedBy::Person)
        && stored == Some(crate::permissions::ask::todo::APPROVE)
        && query_col(tx, PLANNED, &[&todo.0]).await?;
    crate::permissions::write_grant::card_ended(tx, todo.0, approved).await?;
    if matches!(ended_by, EndedBy::Person)
        && let Some(words) = answer
        && let Some(once_key) = row.get::<_, Option<&str>>(3)
    {
        // An answer without words, such as a file alone, answers the question too.
        record_question_answer(tx, once_key, row.get(4), row.get(5), words).await?;
    }
    if matches!(ended_by, EndedBy::Person)
        && let Some(words) = answer.filter(|w| !w.is_empty())
        && let Some(once_key) = row.get::<_, Option<&str>>(3)
    {
        super::acts::answered(tx, once_key, words).await?;
        super::outward::answered(tx, once_key, row.get(4), words).await?;
        if let Err(reason) =
            crate::intake::routine_proposal_answered(tx, todo, once_key, words).await?
        {
            if is_routine_proposal {
                tx.batch_execute("ROLLBACK TO SAVEPOINT todo_close_settle")
                    .await?;
                tx.batch_execute("RELEASE SAVEPOINT todo_close_settle")
                    .await?;
            }
            return Ok(CloseOutcome::Refused(reason));
        }
    }
    if is_routine_proposal {
        tx.batch_execute("RELEASE SAVEPOINT todo_close_settle")
            .await?;
    }
    if let Some(once_key) = row.get::<_, Option<&str>>(3) {
        show_next(tx, once_key).await?;
    }
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        let goal = GoalId(goal);
        touch(tx, goal).await?;
        if let Some((origin, message)) = ended_by.decides() {
            let said = match (note, stored) {
                (Some(n), Some(w)) => format!("{n} (the person: {w})"),
                (n, a) => n.or(a).unwrap_or_default().to_owned(),
            };
            let sentence = format!("{} -> {said}", row.get::<_, &str>(1));
            // The work went ahead on the recommendation: a different answer corrects it.
            let corrected = match (origin, stored) {
                (Origin::Person, Some(words)) => {
                    query_opt_col::<String>(tx, WENT_AHEAD, &[&todo.0])
                        .await?
                        .filter(|went| went != words)
                        .map(|went| format!("corrects the default: {went}"))
                }
                _ => None,
            };
            let decision = Decision {
                content: Content::Sentence(&sentence),
                origin,
                tier: row.get::<_, bool>(2).then_some(3),
                todo: Some(todo),
                message,
                why: corrected.as_deref(),
                turn: None,
            };
            decision_add(tx, goal, decision).await?;
        }
    }
    Ok(CloseOutcome::Closed)
}

/// How long a question asked in a conversation waits for the person before it goes ahead on its recommendation, unless
/// their next message comes first (lina#112): `LINA_QUESTION_WAIT_SECS`, five minutes when unset.
pub fn question_wait() -> std::time::Duration {
    let secs = std::env::var("LINA_QUESTION_WAIT_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok());
    std::time::Duration::from_secs(secs.unwrap_or(300))
}

/// Has the open question `todo` go ahead on its recommendation at `until` when nobody answers it before. The store
/// refuses it on a question at the gate: an approval card or a matching of people's accounts. One on hold takes none.
pub async fn todo_wait(
    tx: &Transaction<'_>,
    todo: TodoId,
    until: SystemTime,
) -> Result<(), StoreError> {
    exec(tx, WAIT, &[&todo.0, &until]).await
}

/// What [`todo_hold`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum HoldSet {
    /// The hold was set or lifted. The goal is the one whose session works on the recommendation: it did until the hold,
    /// or it does again now.
    Changed(Option<GoalId>),
    Unchanged,
    Unknown,
    Refused,
}

/// The person puts an open question on hold, or lifts the hold (lina#607). While it stands the question never goes ahead
/// on its recommendation; only an answer, lifting it, or asking it as a judgement ends it. A lifted question that still has
/// a recommendation waits again from now, or goes on where its goal's session had gone ahead.
pub async fn todo_hold(
    tx: &Transaction<'_>,
    todo: TodoId,
    hold: bool,
) -> Result<HoldSet, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(HOLD_ROW, &[&todo.0]).await? else {
        return Ok(HoldSet::Unknown);
    };
    if !row.get::<_, bool>(0) {
        return Ok(HoldSet::Refused);
    }
    if row.get::<_, bool>(1) == hold {
        return Ok(HoldSet::Unchanged);
    }
    let goal: Option<Uuid> = row.get(2);
    let ahead = if hold {
        let ahead: bool = query_col(tx, AHEAD, &[&todo.0]).await?;
        if !exec_hit(tx, HOLD, &[&todo.0]).await? {
            return Ok(HoldSet::Refused);
        }
        // Nothing more is sent about it, and it waits for the person, so the icon counts it.
        outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
        outgoing::reopen_for_item(tx, "todo", &todo.0.to_string()).await?;
        if let Some(once_key) = row.get::<_, Option<&str>>(3) {
            show_next(tx, once_key).await?;
        }
        ahead
    } else {
        exec(tx, LIFT, &[&todo.0]).await?;
        let ahead: bool = query_col(tx, AHEAD, &[&todo.0]).await?;
        if ahead {
            outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
        } else if !row.get::<_, &str>(4).is_empty() {
            todo_wait(tx, todo, SystemTime::now() + question_wait()).await?;
        }
        ahead
    };
    emit(tx, Kind::Todo, todo.0, goal).await?;
    Ok(HoldSet::Changed(goal.filter(|_| ahead).map(GoalId)))
}

/// The open to-dos whose wait for the person ended by `now`.
pub async fn todos_default_due(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<TodoId>, StoreError> {
    query_map(tx, DUE_DEFAULT, &[&SystemTime::from(now)], |r| {
        TodoId(r.get(0))
    })
    .await
}

/// Ends a question nobody answered with its recommendation, and records it on its goal as decided by default
/// (lina#112). `None` when it is no longer open or carries no recommendation; else the goal it is on, if any.
/// Ends `todo` with its recommendation: when the person's next message did not answer it (`Ending::Heard`), or when its
/// wait is over at the time given (`Ending::Due`), which is checked again under the lock (lina#730).
pub async fn todo_default(
    tx: &Transaction<'_>,
    todo: TodoId,
    ending: Ending,
) -> Result<Option<Option<GoalId>>, StoreError> {
    let due = match ending {
        Ending::Heard => None,
        Ending::Due(at) => Some(SystemTime::from(at)),
    };
    lock(tx).await?;
    let Some(row) = tx.query_opt(DEFAULTED, &[&todo.0, &due]).await? else {
        return Ok(None);
    };
    card_event(tx, todo).await?;
    outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
    let (what, recommend): (&str, &str) = (row.get(1), row.get(2));
    if let Some(once_key) = row.get::<_, Option<&str>>(3) {
        record_question_answer(tx, once_key, row.get(4), row.get(5), recommend).await?;
        show_next(tx, once_key).await?;
    }
    let goal = row.get::<_, Option<Uuid>>(0).map(GoalId);
    if let Some(goal) = goal {
        went_ahead(tx, goal, todo, what, recommend).await?;
    }
    Ok(Some(goal))
}

/// Records on `goal` that the work goes ahead on `recommend` for the question `what`, nobody having answered it.
pub async fn went_ahead(
    tx: &Transaction<'_>,
    goal: GoalId,
    todo: TodoId,
    what: &str,
    recommend: &str,
) -> Result<(), StoreError> {
    touch(tx, goal).await?;
    exec(tx, NO_WAIT, &[&todo.0]).await?;
    outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
    let sentence = format!("{what} -> {recommend}");
    let decision = Decision {
        content: Content::Sentence(&sentence),
        origin: Origin::Default,
        tier: None,
        todo: Some(todo),
        message: None,
        why: Some("nobody answered"),
        turn: None,
    };
    decision_add(tx, goal, decision).await
}

/// An open to-do the person sees, and whether the asking agent keeps it.
pub(crate) struct OpenTitle {
    pub todo: TodoId,
    pub what: String,
    pub own: bool,
}

pub(crate) async fn todos_titled(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<OpenTitle>, StoreError> {
    let sql = "SELECT todo_id, what, keeper = $1 FROM goals.todos
        WHERE state = 'open' AND shown_at IS NOT NULL AND approval IS NULL";
    query_map(tx, sql, &[&agent.as_str()], |row| OpenTitle {
        todo: TodoId(row.get(0)),
        what: row.get(1),
        own: row.get(2),
    })
    .await
}

/// The person ends an open to-do they may check off, with `words` as its answer. A question or a card is not one, nor is
/// a question that went ahead, which [`todo_answer`] would open again to correct.
pub(crate) async fn todo_check_off(
    tx: &Transaction<'_>,
    todo: TodoId,
    words: &str,
) -> Result<Answered, StoreError> {
    lock(tx).await?;
    let state = query_opt_col::<String>(tx, ROW, &[&todo.0]).await?;
    if state.as_deref() != Some("open") {
        return Ok(Answered::NotOpen);
    }
    if !super::read::todo_endable(tx, todo).await? {
        return Ok(Answered::NotEndable);
    }
    todo_answer(tx, todo, Answer::Text(words)).await
}

/// The day after today where the person is.
pub(crate) async fn tomorrow(
    tx: &Transaction<'_>,
    keeper: &AgentId,
) -> Result<NaiveDate, StoreError> {
    let zone = super::drive::zone_in_tx(tx, keeper).await?;
    let start_hour = crate::settings::day_start_hour(tx).await?;
    let today = crate::day::person_day_in(outgoing::now_utc(), &zone, start_hour);
    Ok(today + chrono::Days::new(1))
}

/// Moves an open to-do's due day, and its notification with it.
pub(crate) async fn todo_defer(
    tx: &Transaction<'_>,
    todo: TodoId,
    due: NaiveDate,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let sql = "SELECT what, why, recommend, material, options FROM goals.todos
        WHERE todo_id = $1 AND state = 'open' AND approval IS NULL";
    let Some(row) = tx.query_opt(sql, &[&todo.0]).await? else {
        return Ok(false);
    };
    exec(tx, DUE, &[&todo.0, &Some(due.to_string())]).await?;
    let options: Vec<String> = row.get(4);
    let same = Revision {
        what: row.get(0),
        why: row.get(1),
        recommend: row.get(2),
        material: row.get(3),
        options: &options,
    };
    todo_revise(tx, todo, same).await
}

fn due_end_of_day(due: Option<NaiveDate>, zone: &str) -> Option<DateTime<Utc>> {
    use chrono::TimeZone as _;
    let tz = outgoing::dispatch::parse_zone(zone);
    due.and_then(|d| {
        let naive = d.and_hms_opt(23, 59, 59)?;
        tz.from_local_datetime(&naive)
            .earliest()
            .or_else(|| tz.from_local_datetime(&naive).latest())
            .map(|dt| dt.with_timezone(&Utc))
    })
}

fn outgoing_attention(
    what: &str,
    options: &[String],
    recommend: &str,
) -> (outgoing::Purpose, Option<Attention>) {
    let has_option = options.iter().any(|o| !o.trim().is_empty());
    if !what.trim().is_empty() && has_option && !recommend.trim().is_empty() {
        (
            outgoing::Purpose::Attention,
            Some(Attention {
                question: what.to_owned(),
                options: options.to_vec(),
                recommended: recommend.to_owned(),
            }),
        )
    } else {
        (outgoing::Purpose::Answer, None)
    }
}

pub async fn todo_revise(
    tx: &Transaction<'_>,
    todo: TodoId,
    revision: Revision<'_>,
) -> Result<bool, StoreError> {
    revise_with_outgoing(tx, todo, revision, false, false).await
}

pub(super) async fn revise_with_outgoing(
    tx: &Transaction<'_>,
    todo: TodoId,
    revision: Revision<'_>,
    requeue: bool,
    promote_blocking: bool,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(
            REVISE,
            &[
                &todo.0,
                &revision.what,
                &revision.why,
                &revision.recommend,
                &revision.material,
                &revision.options,
            ],
        )
        .await?
    else {
        return Ok(false);
    };
    let goal: Option<Uuid> = row.get(0);
    let keeper = AgentId::new(row.get::<_, String>(1));
    let due = row
        .get::<_, Option<String>>(2)
        .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());
    let zone = super::drive::zone_in_tx(tx, &keeper).await?;
    let due_at = due_end_of_day(due, &zone);
    let (purpose, attention) =
        outgoing_attention(revision.what, revision.options, revision.recommend);
    let todo_str = todo.0.to_string();
    let res = outgoing::sync_for_item(
        tx,
        "todo",
        &todo_str,
        OutgoingSync {
            title: revision.what,
            body: revision.why,
            purpose,
            attention,
            due_at,
            // The person said to wait (lina#607), so asking again adds no notification. One not sent yet stays.
            requeue: requeue && !row.get::<_, bool>(3),
            promote_blocking,
        },
        outgoing::now_utc(),
        &zone,
    )
    .await;
    if let Err(OutgoingError::Store(err)) = res {
        return Err(err);
    }
    card_event(tx, todo).await?;
    if let Some(goal) = goal {
        touch(tx, GoalId(goal)).await?;
    }
    Ok(true)
}

/// The same question as a row's (lina#766): its text, `$text`, up to case, spacing and end punctuation, and its
/// options, `$options`, as a set.
macro_rules! same_question {
    ($text:literal, $options:literal) => {
        concat!(
            "lower(regexp_replace(regexp_replace(btrim(what), '\\s+', ' ', 'g'), '[\\s?.!？。！]+$', ''))
            = lower(regexp_replace(regexp_replace(btrim(", $text, "), '\\s+', ' ', 'g'), '[\\s?.!？。！]+$', ''))
            AND coalesce((SELECT array_agg(o ORDER BY o) FROM unnest(options) AS o), '{}')
            = coalesce((SELECT array_agg(o ORDER BY o) FROM unnest(", $options, "::text[]) AS o), '{}')"
        )
    };
}

/// Where a decision was asked, the only place its earlier answer stands for it (lina#766).
#[derive(Clone, Copy, Debug)]
pub enum AskedIn {
    Goal(GoalId),
    /// A conversation, for a decision outside goals.
    Conversation(Uuid),
}

/// The person's answer to the same decision this agent asked before in the same place (lina#766): the same text up to
/// case, spacing and end punctuation, and the same options as a set. A judgement never counts: it is asked each time.
/// Outside goals only a to-do asked in this very conversation counts (`$5`); one with no known conversation never does.
const ANSWERED_BEFORE: &str = concat!(
    "SELECT todo_id, answer FROM goals.todos
    WHERE keeper = $1 AND (goal_id = $2 OR $2::uuid IS NULL AND goal_id IS NULL AND asked_in = $5)
        AND opened_by = 'agent' AND once_key IS NULL
        AND state = 'done' AND ended_by = 'person' AND answer IS NOT NULL AND answer <> '' AND NOT judgement
        AND cardinality(options) > 0 AND ",
    same_question!("$3", "$4"),
    " ORDER BY state_at DESC, todo_id LIMIT 1"
);

/// The answer the person gave to the same clarification question in one conversation (`$1` its question prefix): the
/// same key (`$2`), or the same text (`$3`) with the same choices (`$4`). A secret, a judgement and an approval never
/// count.
const QUESTION_ANSWERED_BEFORE: &str = concat!(
    "SELECT answer FROM goals.todos WHERE state = 'done' AND ended_by = 'person' AND answer IS NOT NULL AND answer <> ''
        AND starts_with(once_key, $1 || 'clarify:') AND split_part(substr(once_key, length($1) + 9), ':', 2) = ''
        AND NOT judgement AND approval IS NULL
        AND (once_key = $2 OR ",
    same_question!("$3", "$4"),
    ") ORDER BY state_at DESC, todo_id LIMIT 1"
);

/// The person's answer to a clarification question asked again in the conversation of `prefix` (lina#766), for
/// [`crate::permissions::ask::todo::Todo::can_reuse_answer`], which decides which questions may take one.
pub async fn question_answered_before(
    tx: &Transaction<'_>,
    prefix: &str,
    once_key: &str,
    what: &str,
    options: &[String],
) -> Result<Option<String>, StoreError> {
    let row = tx
        .query_opt(
            QUESTION_ANSWERED_BEFORE,
            &[&prefix, &once_key, &what, &options],
        )
        .await?;
    Ok(row
        .map(|r| crate::talk::goals::answered_words(r.get(0)).to_owned())
        .filter(|answer| !answer.is_empty()))
}

pub async fn todo_answered_before(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    asked_in: AskedIn,
    what: &str,
    options: &[String],
) -> Result<Option<(TodoId, String)>, StoreError> {
    if options.is_empty() {
        return Ok(None);
    }
    let (goal, conversation) = match asked_in {
        AskedIn::Goal(g) => (Some(g.0), None),
        AskedIn::Conversation(c) => (None, Some(c)),
    };
    let row = tx
        .query_opt(
            ANSWERED_BEFORE,
            &[&keeper.as_str(), &goal, &what, &options, &conversation],
        )
        .await?;
    Ok(row.map(|r| (TodoId(r.get(0)), r.get(1))))
}

/// A to-do outside goals opened in `$2` (`$3`) is asked there; one asked again from another conversation no longer has
/// a known one.
const ASKED_IN: &str = "UPDATE goals.todos SET asked_in = CASE WHEN $3 THEN $2::uuid WHEN asked_in = $2::uuid THEN asked_in END
    WHERE todo_id = $1";

/// Records the conversation a to-do outside goals was asked in (lina#766): `opened` for a new to-do, otherwise one
/// asked again.
pub async fn todo_asked_in(
    tx: &Transaction<'_>,
    todo: TodoId,
    conversation: Uuid,
    opened: bool,
) -> Result<(), StoreError> {
    tx.execute(ASKED_IN, &[&todo.0, &conversation, &opened])
        .await?;
    Ok(())
}

pub async fn todo_ask_again(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let (goal, task) = (new.goal.map(|g| g.0), new.task.map(|t| t.0));
    let Some(row) = tx
        .query_opt(ASKED, &[&keeper.as_str(), &goal, &new.what, &task])
        .await?
    else {
        return Ok(None);
    };
    let todo = TodoId(row.get(0));
    let kept_judgement: bool = row.get(1);
    // The trailing revise emits the event, marks the adopted goal changed, and syncs outgoing.
    exec(tx, ADOPT, &[&todo.0, &goal, &task, &new.judgement]).await?;
    exec(tx, DUE, &[&todo.0, &new.due.map(|d| d.to_string())]).await?;
    let rev = Revision {
        what: new.what,
        why: new.why,
        // An ordinary question asked again on a card kept as a judgement loses its recommendation, which would bring
        // back a default recorded before (lina#2033). A judgement asked again passes through as given: `todo_open`
        // and `clarify` already refuse a recommendation on one.
        recommend: if kept_judgement && !new.judgement {
            ""
        } else {
            new.recommend
        },
        material: new.material,
        options: new.options,
    };
    let promote_blocking = !new.held || new.judgement || new.goal.is_some();
    revise_with_outgoing(tx, todo, rev, true, promote_blocking).await?;
    Ok(Some(todo))
}

pub async fn todo_answer(
    tx: &Transaction<'_>,
    todo: TodoId,
    answer: Answer<'_>,
) -> Result<Answered, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(STATE, &[&todo.0]).await? else {
        return Ok(if query_col(tx, IS_ITEM, &[&todo.0]).await? {
            Answered::NotOpen
        } else {
            Answered::Unknown
        });
    };
    let defaulted: bool = row.get(5);
    if row.get::<_, &str>(0) != "open" && !(defaulted && !matches!(answer, Answer::Rest)) {
        return Ok(Answered::NotOpen);
    }
    if row.get::<_, bool>(8) {
        return Ok(Answered::WaitsForRead);
    }
    if row.get::<_, bool>(7)
        && matches!(
            answer,
            Answer::Option(crate::permissions::ask::todo::APPROVE)
        )
    {
        return Ok(Answered::Refused(
            "The approval request has expired.".into(),
        ));
    }
    // What the work had read may be gone since the card was written. The card says so now, and this approve is of the
    // words before it.
    if let Answer::Option(crate::permissions::ask::todo::APPROVE) = answer
        && let Some(once_key) = row.get::<_, Option<&str>>(9)
        && super::outward::hold(tx, once_key).await?.is_some()
    {
        return Ok(Answered::Refused(
            crate::permissions::outward::WITHDRAWN.into(),
        ));
    }
    // An approval card ends only on its own approve or reject (lina#772): typed words are neither.
    if row.get::<_, bool>(6) && matches!(answer, Answer::Text(_)) {
        return Ok(Answered::NotAnOption);
    }
    let answer = match answer {
        Answer::Text(words) if words.trim().is_empty() => {
            if !super::read::todo_endable(tx, todo).await? {
                return Ok(Answered::NotEndable);
            }
            Answer::Text("")
        }
        other => other,
    };
    let (options, recommend): (Vec<String>, &str) = (row.get(1), row.get(2));
    let closing = match answer {
        Answer::Option(opt) if !options.iter().any(|offered| offered == opt) => {
            return Ok(Answered::NotAnOption);
        }
        Answer::Rest if row.get(4) => return Ok(Answered::Judgement),
        Answer::Rest if recommend.is_empty() => return Ok(Answered::NoRecommendation),
        Answer::Rest if row.get(6) => return Ok(Answered::NotAnOption),
        Answer::Option(words) | Answer::Text(words) => words,
        Answer::Rest => recommend,
    };
    let rest = matches!(answer, Answer::Rest);
    let mut ended = Vec::new();
    if defaulted {
        exec(tx, UNDEFAULT, &[&todo.0]).await?;
    }
    if let Some(reason) = person_close(tx, todo, closing, rest, &mut ended).await? {
        return Ok(Answered::Refused(reason));
    }
    // On a goal the decision rows record the correction (crate::goals::todo_close); elsewhere the to-do does.
    if defaulted && closing != recommend {
        let note = format!("corrects the default: {recommend}");
        exec(tx, CORRECTED, &[&todo.0, &note]).await?;
    }
    if let (true, Some(goal)) = (rest, row.get::<_, Option<Uuid>>(3)) {
        for other in tx.query(RECOMMENDED, &[&goal, &todo.0]).await? {
            if let Some(reason) =
                person_close(tx, TodoId(other.get(0)), other.get(1), rest, &mut ended).await?
            {
                return Ok(Answered::Refused(reason));
            }
        }
    }
    Ok(Answered::Ended(ended))
}

async fn person_close(
    tx: &Transaction<'_>,
    todo: TodoId,
    answer: &str,
    rest: bool,
    ended: &mut Vec<TodoId>,
) -> Result<Option<String>, StoreError> {
    let group = tx.query(GROUP, &[&todo.0, &rest]).await?;
    for closing in std::iter::once(todo).chain(group.iter().map(|r| TodoId(r.get(0)))) {
        match close_checked(tx, closing, Some(answer), EndedBy::Person, None).await? {
            CloseOutcome::Closed => ended.push(closing),
            CloseOutcome::NotOpen => {}
            CloseOutcome::Refused(reason) => return Ok(Some(reason)),
        }
    }
    Ok(None)
}

const CARD_META: &str = "SELECT keeper, once_key, state, ended_by, answer, what, approval,
        CASE WHEN approval #> '{data,valid_until}' IS NULL THEN false
             WHEN jsonb_typeof(approval #> '{data,valid_until}') = 'number'
                  THEN (approval #> '{data,valid_until}')::numeric <= extract(epoch FROM clock_timestamp())
             ELSE true END
    FROM goals.todos WHERE todo_id = $1 FOR SHARE";

#[derive(Clone, Debug)]
pub struct ApprovalCardMeta {
    pub keeper: AgentId,
    pub once_key: Option<String>,
    pub state: String,
    pub ended_by: Option<String>,
    pub answer: Option<String>,
    pub what: String,
    pub approval: Option<Value>,
    pub expired: bool,
}

pub async fn approval_card_meta(
    tx: &Transaction<'_>,
    todo: TodoId,
) -> Result<Option<ApprovalCardMeta>, StoreError> {
    Ok(tx
        .query_opt(CARD_META, &[&todo.0])
        .await?
        .map(|r| ApprovalCardMeta {
            keeper: AgentId::new(r.get::<_, String>(0)),
            once_key: r.get(1),
            state: r.get(2),
            ended_by: r.get(3),
            answer: r.get(4),
            what: r.get(5),
            approval: r.get(6),
            expired: r.get(7),
        }))
}

pub(crate) async fn approved_mcp(
    tx: &Transaction<'_>,
    id: Uuid,
    agent: &AgentId,
    data: &Value,
) -> Result<bool, StoreError> {
    let sql = "SELECT 1 FROM goals.todos WHERE todo_id=$1 AND keeper=$2 AND answer='approve' AND state='done'
        AND approval->>'code'='mcp_connect' AND approval->'data'=$3 FOR SHARE";
    Ok(tx
        .query_opt(sql, &[&id, &agent.as_str(), data])
        .await?
        .is_some())
}

/// Judgement to-dos on `goal` matching `reference` by UUID or trimmed `what` (open or answered, lina#2171).
pub(crate) async fn judgement_todos(
    tx: &Transaction<'_>,
    goal: GoalId,
    reference: &str,
) -> Result<Vec<TodoId>, StoreError> {
    let rows = if let Ok(id) = Uuid::parse_str(reference) {
        tx.query(
            "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND todo_id = $2",
            &[&goal.0, &id],
        )
        .await?
    } else {
        tx.query(
            "SELECT todo_id FROM goals.todos WHERE goal_id = $1 AND judgement AND btrim(what) = $2",
            &[&goal.0, &reference],
        )
        .await?
    };
    Ok(rows.into_iter().map(|r| TodoId(r.get(0))).collect())
}
