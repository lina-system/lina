//! A to-do is what the person does (something they wrote, or a decision, an answer or an approval an agent needs from
//! them), with a keeper agent that reminds them: open until someone ends it.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::time::SystemTime;
use tokio_postgres::Row;
use uuid::Uuid;

use super::{
    Content, Decision, GoalId, Kind, Origin, TaskId, TodoId, decision_add, event, lock, touch,
};
use crate::store::{AgentId, StoreError, Transaction};

/// A to-do on a task belongs to the task's goal, whatever goal the caller named; the conflict on todos_once refuses a
/// second open to-do with its key.
const OPEN: &str = "INSERT INTO work.todos (todo_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           once_key, options, due, judgement, same_as, opened_by, shown_at)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM work.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9,
            $10, $11::text::date, $12, $13, $14, CASE WHEN $15 THEN NULL ELSE now() END)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";

const APPROVAL: &str = "UPDATE work.todos SET approval = $2 WHERE todo_id = $1";

/// `due`: the held to-dos to show at the instant $1 in the person's zone $2, oldest first. They are the open ones made by
/// the latest set time of that day that has come, as many as the ceiling leaves after the ones shown at a set time that
/// day (at_set_time). The ceiling and the set times are the newest work settings', else five a day at
/// 09:00 and 18:00.
macro_rules! due {
    () => {
        "WITH newest AS (SELECT settings FROM work.settings ORDER BY rev DESC LIMIT 1),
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
            FROM rule LEFT JOIN work.todos w
                ON w.at_set_time AND (w.shown_at AT TIME ZONE $2)::date = rule.local::date
            GROUP BY rule.ceiling),
        due AS (
            SELECT w.todo_id, w.keeper, w.created_at FROM work.todos w JOIN slot ON w.created_at <= slot.at
            WHERE w.state = 'open' AND w.shown_at IS NULL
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
    "UPDATE work.todos SET shown_at = $1, at_set_time = true
    WHERE todo_id = $3 AND todo_id IN (SELECT todo_id FROM due)
    RETURNING todo_id"
);

/// Whether the goal `$goal` has other work with the task `$task`, which may be null, left out: a run queued, running or
/// being checked, another task ready to start (as `ready` of the view work.goal_stand), or a handed task whose linked
/// goal is open.
macro_rules! busy {
    ($goal:literal, $task:literal) => {
        concat!(
            "(EXISTS (SELECT FROM work.runs r JOIN work.tasks t USING (task_id)
                     WHERE t.goal_id = ",
            $goal,
            " AND r.state IN ('queued', 'running', 'checking'))
              OR EXISTS (SELECT FROM work.tasks t
                     WHERE t.goal_id = ",
            $goal,
            " AND t.task_id IS DISTINCT FROM ",
            $task,
            " AND t.state = 'planned' AND t.doer IS NULL
                       AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
                       AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d
                                            WHERE d.goal_id = t.goal_id AND d.state = 'done')
                       AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open'))
              OR EXISTS (SELECT FROM work.tasks t JOIN work.goals l ON l.task_id = t.task_id AND l.state = 'open'
                     WHERE t.goal_id = ",
            $goal,
            " AND t.state = 'planned'))"
        )
    };
}

const BUSY: &str = concat!("SELECT ", busy!("$1", "$2::uuid"));

/// The held to-dos whose goal has no other work, oldest first. Each parks its own task, so none is left out.
const IDLE: &str = concat!(
    "SELECT held.todo_id, held.keeper FROM work.todos held
    WHERE held.state = 'open' AND held.shown_at IS NULL AND held.goal_id IS NOT NULL AND NOT ",
    busy!("held.goal_id", "NULL::uuid"),
    " ORDER BY held.created_at, held.todo_id"
);

const RELEASE: &str = "UPDATE work.todos SET shown_at = now()
    WHERE todo_id = $1 AND state = 'open' AND shown_at IS NULL
    RETURNING todo_id";

/// A to-do the core raised is no change of the goal's session, so it ends no run of wakes that changed nothing.
const RAISED: &str = "UPDATE work.goals SET changed_at = now() WHERE goal_id = $1";

/// The sentence of a to-do the core just raised. It belongs to that raise, so it does not reset `wake_tries` the way
/// `line_set` does: a line the session writes is a change, and this one is not.
const LINE: &str = "UPDATE work.todos SET line = $2 WHERE todo_id = $1 RETURNING todo_id";

const CLOSE: &str =
    "UPDATE work.todos SET state = 'done', answer = $2, note = $4, ended_by = $3, answer_source = $5, state_at = now()
    WHERE todo_id = $1 AND state = 'open'
    RETURNING goal_id, what, judgement, once_key, created_at";

const ONCE_KEY: &str = "SELECT once_key FROM work.todos WHERE todo_id = $1";

const REOPEN: &str =
    "UPDATE work.todos SET state = 'open', answer = NULL, note = NULL, ended_by = NULL, answer_source = NULL, state_at = now()
    WHERE todo_id = $1 AND state = 'done' AND ended_by = 'person'
        AND (once_key IS NULL OR NOT EXISTS (SELECT 1 FROM work.todos other WHERE other.once_key = work.todos.once_key AND other.state = 'open'))
    RETURNING goal_id";

const ROW: &str = "SELECT state FROM work.todos WHERE todo_id = $1";

const REVISE: &str =
    "UPDATE work.todos SET what = $2, why = $3, recommend = $4, material = $5, options = $6,
        state = 'open', answer = NULL, note = NULL, ended_by = NULL, answer_source = NULL, state_at = now()
    WHERE todo_id = $1
    RETURNING goal_id";

/// The to-do of the agent's with this question, open or ended by the agent with no answer of the person's, whose goal
/// and task each agree with the call's ($2, $4): none on either side, or the same. An open one first, then the latest
/// ended.
const ASKED: &str = "SELECT todo_id FROM work.todos
    WHERE keeper = $1 AND what = $3 AND once_key IS NULL AND opened_by = 'agent'
        AND (goal_id IS NULL OR $2::uuid IS NULL OR goal_id = $2)
        AND (task_id IS NULL OR $4::uuid IS NULL OR task_id = $4)
        AND (state = 'open' OR ended_by = 'agent' AND answer IS NULL)
    ORDER BY state = 'open' DESC, state_at DESC, todo_id
    LIMIT 1";

/// A to-do asked again takes the call's due date when it gives one, and keeps its own when it gives none.
const DUE: &str = "UPDATE work.todos SET due = coalesce($2::text::date, due) WHERE todo_id = $1";

const STATE: &str =
    "SELECT state, options, recommend, goal_id, judgement FROM work.todos WHERE todo_id = $1";

const IS_ITEM: &str = "SELECT EXISTS (SELECT FROM work.items WHERE item_id = $1)";

/// The other open to-dos of a goal that carry a recommendation and are no judgements, oldest first.
const RECOMMENDED: &str = "SELECT todo_id, recommend FROM work.todos
    WHERE goal_id = $1 AND todo_id <> $2 AND state = 'open' AND recommend <> '' AND NOT judgement
    ORDER BY created_at, todo_id";

/// The open to-dos an agent opened that offer the same set of choices, whatever their order, outside any `once_key`,
/// oldest first, each with where it was opened.
const HELD: &str = "SELECT w.todo_id, w.what, w.goal_id, g.title, t.n
    FROM work.todos w LEFT JOIN work.goals g ON g.goal_id = w.goal_id LEFT JOIN work.tasks t ON t.task_id = w.task_id
    WHERE w.keeper = $1 AND w.state = 'open' AND w.once_key IS NULL AND w.opened_by = 'agent'
        AND cardinality(w.options) > 0
        AND w.options @> $2 AND w.options <@ $2
    ORDER BY w.created_at, w.todo_id";

/// The to-do an agent names as the same decision, when it is open, one the agent opened, and offers the same set of
/// choices; with its goal, its task and the root of its group.
const SAME: &str = "SELECT goal_id, task_id, coalesce(same_as, todo_id), judgement FROM work.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'open' AND once_key IS NULL AND opened_by = 'agent'
        AND cardinality(options) > 0 AND options @> $3 AND options <@ $3";

/// The to-do a goal's open names as the same one, when it is of no goal, becomes that goal's, on its task, and a
/// judgement opened again stays one, so `rest` never ends it. No row when nothing changes.
const ADOPT: &str = "UPDATE work.todos
    SET goal_id = coalesce(goal_id, $2), task_id = coalesce(task_id, $3), judgement = judgement OR $4
    WHERE todo_id = $1
        AND (goal_id IS NULL AND $2::uuid IS NOT NULL OR task_id IS NULL AND $3::uuid IS NOT NULL
             OR NOT judgement AND $4)
    RETURNING goal_id";

/// The other open to-dos of the same group as this one, judgements left out when $2 is true: those the agent named the
/// same decision. A group is its root and every to-do that points at it.
const GROUP: &str =
    "SELECT other.todo_id FROM work.todos other JOIN work.todos todo ON todo.todo_id = $1
    WHERE other.todo_id <> todo.todo_id AND other.keeper = todo.keeper AND other.state = 'open'
        AND coalesce(other.same_as, other.todo_id) = coalesce(todo.same_as, todo.todo_id)
        AND NOT (other.judgement AND $2)
    ORDER BY other.created_at, other.todo_id";

#[derive(Clone, Copy, Debug)]
pub struct NewTodo<'a> {
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    /// The core's key for a to-do it raises, so it never holds two open for one cause.
    pub once_key: Option<&'a str>,
    /// The answers the agent offers; empty for a plain to-do. `recommend` must be one of them when both are set.
    pub options: &'a [String],
    pub due: Option<NaiveDate>,
    /// A decision on the person's ground, which only their own answer to it ends: `Answer::Rest` does not.
    pub judgement: bool,
    /// The to-do is held until a set time ([`todo_show`]): it is not on the person until then.
    pub held: bool,
    pub opened_by: OpenedBy,
}

/// What an agent asks again when the person pushed back: the question, the answers it offers and its recommendation.
#[derive(Clone, Copy, Debug)]
pub struct Revision<'a> {
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    pub options: &'a [String],
}

/// The person's answer to a to-do: one of its options, their own words, or every recommendation of its goal.
#[derive(Clone, Copy, Debug)]
pub enum Answer<'a> {
    Option(&'a str),
    Text(&'a str),
    Rest,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    /// The to-dos it ended, the one in the path first.
    Ended(Vec<TodoId>),
    /// No goal, task or to-do has the id.
    Unknown,
    /// The id is a goal, a task or a to-do that has ended.
    NotOpen,
    /// The option is not one the to-do offers.
    NotAnOption,
    /// `Rest` on a to-do with no recommendation.
    NoRecommendation,
    /// `Rest` on a judgement.
    Judgement,
    /// Empty text where the person cannot end the to-do with nothing said.
    NotEndable,
}

/// An open to-do of an agent with the choices of a new one, and where it was opened.
#[derive(Debug)]
pub struct Held {
    pub todo: TodoId,
    pub what: String,
    /// The goal it belongs to, with its title.
    pub goal: Option<(GoalId, String)>,
    /// The number of the task it is on.
    pub task: Option<i32>,
}

/// What naming a to-do the same decision as `new` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Same {
    /// The named to-do is the one: it took `new`'s goal and task and made no row.
    Merged(TodoId),
    /// The named to-do is of another goal or on another task, so `new` opened a row of its own.
    Opened(TodoId),
    /// The named to-do is not an open to-do the agent keeps with the same choices.
    NotHeld,
}

/// Who opened a to-do: the person for one they added, an agent for one an agent or the core opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenedBy {
    Person,
    Agent,
}

impl OpenedBy {
    fn as_str(self) -> &'static str {
        match self {
            OpenedBy::Person => "person",
            OpenedBy::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndedBy {
    Person,
    Agent(Source),
    Core,
}

/// Where an agent's close found its answer, as the agent says: only the agent knows whether a message answers a to-do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The person's message of this turn, which holds the answer.
    ThisTurn(i64),
    /// Something the person said or chose earlier.
    Earlier,
    /// Evidence, with no word of the person's.
    Evidence,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::ThisTurn(_) => "this_turn",
            Source::Earlier => "earlier",
            Source::Evidence => "evidence",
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
            EndedBy::Agent(source) => Some(source.as_str()),
            _ => None,
        }
    }

    /// Whose decision the answer is and the message that holds it; None when it is nobody's.
    fn decides(self) -> Option<(Origin, Option<i64>)> {
        match self {
            EndedBy::Person => Some((Origin::Person, None)),
            EndedBy::Agent(Source::ThisTurn(word)) => Some((Origin::Person, Some(word))),
            EndedBy::Agent(_) => Some((Origin::Agent, None)),
            EndedBy::Core => None,
        }
    }
}

/// Keeps what an approval's to-do asks the person's yes for, which the item's `todo.approval` shows.
pub async fn todo_approval(
    transaction: &Transaction<'_>,
    todo: TodoId,
    approval: &Value,
) -> Result<(), StoreError> {
    transaction.execute(APPROVAL, &[&todo.0, approval]).await?;
    Ok(())
}

/// Opens a to-do kept by `keeper`; None when an open to-do already holds its `once_key`.
pub async fn todo_open(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    insert(transaction, keeper, new, None).await
}

async fn insert(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
    same_as: Option<TodoId>,
) -> Result<Option<TodoId>, StoreError> {
    lock(transaction).await?;
    let todo = TodoId(Uuid::new_v4());
    let Some(row) = transaction
        .query_opt(
            OPEN,
            &[
                &todo.0,
                &keeper.as_str(),
                &new.goal.map(|goal| goal.0),
                &new.task.map(|task| task.0),
                &new.what,
                &new.why,
                &new.recommend,
                &new.material,
                &new.once_key,
                &new.options,
                &new.due.map(|due| due.to_string()),
                &new.judgement,
                &same_as.map(|root| root.0),
                &new.opened_by.as_str(),
                &new.held,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Todo, todo.0).await?;
    match (row.get::<_, Option<Uuid>>(0), new.once_key) {
        (Some(goal), None) => touch(transaction, GoalId(goal)).await?,
        (Some(goal), Some(_)) => {
            transaction.execute(RAISED, &[&goal]).await?;
        }
        (None, _) => {}
    }
    Ok(Some(todo))
}

/// The held to-dos to show at `at` in the person's `zone`, each with its keeper, in the order to show them.
pub async fn todos_due(
    transaction: &Transaction<'_>,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    let rows = transaction
        .query(DUE_HELD, &[&SystemTime::from(at), &zone])
        .await?;
    Ok(kept(&rows))
}

/// The held to-dos whose goal has no other work, each with its keeper, oldest first.
pub async fn todos_idle(
    transaction: &Transaction<'_>,
) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    Ok(kept(&transaction.query(IDLE, &[]).await?))
}

/// Whether `goal` has other work with `task` left out: while it has none, holding a judgement would stop it.
pub async fn goal_busy(
    transaction: &Transaction<'_>,
    goal: GoalId,
    task: Option<TaskId>,
) -> Result<bool, StoreError> {
    let row = transaction
        .query_one(BUSY, &[&goal.0, &task.map(|task| task.0)])
        .await?;
    Ok(row.get(0))
}

/// Rows of a to-do and its keeper.
fn kept(rows: &[Row]) -> Vec<(TodoId, AgentId)> {
    rows.iter()
        .map(|row| (TodoId(row.get(0)), AgentId::new(row.get::<_, String>(1))))
        .collect()
}

/// Shows the person a held to-do that is still one of [`todos_due`]. False when it is not, so running it again changes
/// nothing.
pub async fn todo_show(
    transaction: &Transaction<'_>,
    todo: TodoId,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction
        .query_opt(SHOW, &[&SystemTime::from(at), &zone, &todo.0])
        .await?
        .is_none()
    {
        return Ok(false);
    }
    event(transaction, Kind::Todo, todo.0).await?;
    Ok(true)
}

/// Shows the person a held to-do at once, outside the set times, so the day's ceiling does not count it. False when it
/// is not open and held.
pub async fn todo_release(transaction: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.query_opt(RELEASE, &[&todo.0]).await?.is_none() {
        return Ok(false);
    }
    event(transaction, Kind::Todo, todo.0).await?;
    Ok(true)
}

/// The open to-dos `keeper` keeps that offer the same set of choices as `options`, in no order, oldest first. A to-do
/// with no choices holds nothing.
pub async fn todo_held(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    options: &[String],
) -> Result<Vec<Held>, StoreError> {
    if options.is_empty() {
        return Ok(Vec::new());
    }
    // The open that follows in this transaction must see every to-do a concurrent session opened.
    lock(transaction).await?;
    let rows = transaction
        .query(HELD, &[&keeper.as_str(), &options])
        .await?;
    Ok(rows
        .iter()
        .map(|row| Held {
            todo: TodoId(row.get(0)),
            what: row.get(1),
            goal: row
                .get::<_, Option<Uuid>>(2)
                .map(|goal| (GoalId(goal), row.get(3))),
            task: row.get(4),
        })
        .collect())
}

/// Names `same_as`, an open to-do of `keeper` with the choices of `new`, as the same decision as `new`. When the two
/// are of no other goal and on no other task, `same_as` is the one: a goal's call makes it the goal's, on its task, and
/// a judgement call makes it a judgement. Otherwise `new` opens as a to-do of its own that the answer to either ends.
pub async fn todo_same(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    same_as: TodoId,
    new: NewTodo<'_>,
) -> Result<Same, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(SAME, &[&same_as.0, &keeper.as_str(), &new.options])
        .await?
    else {
        return Ok(Same::NotHeld);
    };
    let (goal, task) = (new.goal.map(|goal| goal.0), new.task.map(|task| task.0));
    let (held_goal, held_task): (Option<Uuid>, Option<Uuid>) = (row.get(0), row.get(1));
    let agrees = |held: Option<Uuid>, named: Option<Uuid>| {
        held.is_none() || named.is_none() || held == named
    };
    if !(agrees(held_goal, goal) && agrees(held_task, task)) {
        let root = TodoId(row.get(2));
        let opened = insert(transaction, keeper, new, Some(root)).await?;
        return Ok(Same::Opened(
            opened.expect("a to-do with no once key always opens"),
        ));
    }
    if let Some(row) = transaction
        .query_opt(ADOPT, &[&same_as.0, &goal, &task, &new.judgement])
        .await?
    {
        event(transaction, Kind::Todo, same_as.0).await?;
        if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
            touch(transaction, GoalId(goal)).await?;
        }
    }
    Ok(Same::Merged(same_as))
}

/// Writes the sentence of a to-do the core raised, without marking the goal changed. False when no to-do has the id.
pub async fn todo_line(
    transaction: &Transaction<'_>,
    todo: TodoId,
    line: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction
        .query_opt(LINE, &[&todo.0, &line])
        .await?
        .is_none()
    {
        return Ok(false);
    }
    event(transaction, Kind::Todo, todo.0).await?;
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reopened {
    Open,
    /// No to-do has the id.
    Unknown,
    /// It is open, an answer or the core ended it, or an open to-do already holds its once_key.
    Refused,
}

/// Opens again a to-do the person ended. The answer, the note and who ended it are cleared, and the change is one
/// `todo` event. A to-do of a goal marks that goal changed, as closing it did.
pub async fn todo_reopen(
    transaction: &Transaction<'_>,
    todo: TodoId,
) -> Result<Reopened, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(REOPEN, &[&todo.0]).await? else {
        let known = transaction.query_opt(ROW, &[&todo.0]).await?.is_some();
        return Ok(if known {
            Reopened::Refused
        } else {
            Reopened::Unknown
        });
    };
    event(transaction, Kind::Todo, todo.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(Reopened::Open)
}

/// Ends an open to-do with the answer and who ended it. `note` is the agent's line: beside the person's words, or alone
/// when the agent ended it with no answer of theirs. On a goal it is also a decision: the person's answer when they
/// ended it, and the agent's line when an agent did, with the person's words beside it when they are stored, so a
/// sentence of the person's alone never stands as an agent's decision. The answer to a secret question's to-do is not
/// stored: the to-do and the calls that asked keep only that it was answered, by whom and when.
pub async fn todo_close(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: Option<&str>,
    ended_by: EndedBy,
    note: Option<&str>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let secret = transaction
        .query_opt(ONCE_KEY, &[&todo.0])
        .await?
        .and_then(|row| {
            row.get::<_, Option<&str>>(0)
                .and_then(crate::ask::todo::secret)
        })
        .is_some();
    let stored = answer.filter(|_| !secret);
    let Some(row) = transaction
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
        return Ok(false);
    };
    event(transaction, Kind::Todo, todo.0).await?;
    // The person's words on a question's card are on the calls that asked it. A tick says nothing.
    if matches!(ended_by, EndedBy::Person)
        && let Some(words) = answer.filter(|words| !words.is_empty())
        && let Some(once_key) = row.get::<_, Option<&str>>(3)
    {
        crate::ask::todo::answered(transaction, once_key, row.get(4), words).await?;
    }
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        let goal = GoalId(goal);
        touch(transaction, goal).await?;
        if let Some((origin, message)) = ended_by.decides() {
            let said = match (note, stored) {
                (Some(note), Some(words)) => format!("{note} (the person: {words})"),
                (note, answer) => note.or(answer).unwrap_or_default().to_owned(),
            };
            let sentence = format!("{} -> {said}", row.get::<_, &str>(1));
            let decision = Decision {
                content: Content::Sentence(&sentence),
                origin,
                tier: row.get::<_, bool>(2).then_some(3),
                todo: Some(todo),
                message,
                why: None,
            };
            decision_add(transaction, goal, decision).await?;
        }
    }
    Ok(true)
}

/// Changes the to-do in place and leaves it open, so its id and its card stay; an ended to-do opens again with no answer.
/// False when no to-do has the id.
pub async fn todo_revise(
    transaction: &Transaction<'_>,
    todo: TodoId,
    revision: Revision<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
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
    event(transaction, Kind::Todo, todo.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(true)
}

/// Asks again, in place, the question `new` puts when its keeper holds it open or ended it with no answer of the
/// person's, on the goal and task of `new` or none: that to-do takes `new`'s words and choices, its due date when `new`
/// gives one, its goal and task when it had none, becomes a judgement when `new` is one, and is open, so the question keeps one card. None when there is no
/// such to-do.
pub async fn todo_ask_again(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(
            ASKED,
            &[
                &keeper.as_str(),
                &new.goal.map(|goal| goal.0),
                &new.what,
                &new.task.map(|task| task.0),
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    let todo = TodoId(row.get(0));
    // The revise that follows writes the event and marks the goal it now has changed.
    transaction
        .execute(
            ADOPT,
            &[
                &todo.0,
                &new.goal.map(|goal| goal.0),
                &new.task.map(|task| task.0),
                &new.judgement,
            ],
        )
        .await?;
    transaction
        .execute(DUE, &[&todo.0, &new.due.map(|due| due.to_string())])
        .await?;
    let revision = Revision {
        what: new.what,
        why: new.why,
        recommend: new.recommend,
        material: new.material,
        options: new.options,
    };
    todo_revise(transaction, todo, revision).await?;
    Ok(Some(todo))
}

/// Ends the open to-do with the person's answer, each to-do it ends as the person's, with every open to-do the agent
/// named the same decision. `Rest` also ends every other open to-do of the goal that has a recommendation, each with its own and
/// with its group, so the answer to one to-do can release others.
/// A judgement is neither answered by `Rest` nor ended with the rest.
pub async fn todo_answer(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: Answer<'_>,
) -> Result<Answered, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(STATE, &[&todo.0]).await? else {
        let known: bool = transaction.query_one(IS_ITEM, &[&todo.0]).await?.get(0);
        return Ok(if known {
            Answered::NotOpen
        } else {
            Answered::Unknown
        });
    };
    if row.get::<_, &str>(0) != "open" {
        return Ok(Answered::NotOpen);
    }
    // A tick is nothing said. It is taken only where the item read says the person can end it that way.
    let answer = match answer {
        Answer::Text(words) if words.trim().is_empty() => {
            if !super::read::todo_endable(transaction, todo).await? {
                return Ok(Answered::NotEndable);
            }
            Answer::Text("")
        }
        other => other,
    };
    let (options, recommend): (Vec<String>, &str) = (row.get(1), row.get(2));
    let closing = match answer {
        Answer::Option(option) if !options.iter().any(|offered| offered == option) => {
            return Ok(Answered::NotAnOption);
        }
        Answer::Rest if row.get(4) => return Ok(Answered::Judgement),
        Answer::Rest if recommend.is_empty() => return Ok(Answered::NoRecommendation),
        Answer::Option(words) | Answer::Text(words) => words,
        Answer::Rest => recommend,
    };
    let rest = matches!(answer, Answer::Rest);
    let mut ended = Vec::new();
    person_close(transaction, todo, closing, rest, &mut ended).await?;
    if let (true, Some(goal)) = (rest, row.get::<_, Option<Uuid>>(3)) {
        for other in transaction.query(RECOMMENDED, &[&goal, &todo.0]).await? {
            person_close(
                transaction,
                TodoId(other.get(0)),
                other.get(1),
                rest,
                &mut ended,
            )
            .await?;
        }
    }
    Ok(Answered::Ended(ended))
}

/// Ends the to-do as the person's and every open to-do of its group with the same answer, adding each one it ends to
/// `ended`. A `Rest` answer ends no judgement of the group.
async fn person_close(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: &str,
    rest: bool,
    ended: &mut Vec<TodoId>,
) -> Result<(), StoreError> {
    let group = transaction.query(GROUP, &[&todo.0, &rest]).await?;
    for closing in std::iter::once(todo).chain(group.iter().map(|other| TodoId(other.get(0)))) {
        if todo_close(transaction, closing, Some(answer), EndedBy::Person, None).await? {
            ended.push(closing);
        }
    }
    Ok(())
}
