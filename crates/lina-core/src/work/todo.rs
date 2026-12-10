//! To-dos kept by an agent and answered by the person or resolved by the agent/core.

use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use tokio_postgres::Row;
use uuid::Uuid;

use super::{
    Content, Decision, GoalId, Kind, Origin, TaskId, TodoId, decision_add, emit, event, exec,
    exists, lock, lock_exec_event, query_col, query_map, query_opt_col, touch,
};
use crate::store::{AgentId, StoreError, Transaction};

const OPEN: &str = "INSERT INTO work.todos (todo_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           once_key, options, due, judgement, same_as, opened_by, shown_at)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM work.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9,
            $10, $11::text::date, $12, $13, $14, CASE WHEN $15 THEN NULL ELSE now() END)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";
const APPROVAL: &str = "UPDATE work.todos SET approval = $2 WHERE todo_id = $1";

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
    "UPDATE work.todos SET shown_at = $1, at_set_time = true WHERE todo_id = $3 AND todo_id IN (SELECT todo_id FROM due)"
);

macro_rules! busy {
    ($goal:literal, $task:literal) => {
        concat!(
            "(EXISTS (SELECT FROM work.runs r JOIN work.tasks t USING (task_id)
                     WHERE t.goal_id = ", $goal, " AND r.state IN ('queued', 'running', 'checking'))
              OR EXISTS (SELECT FROM work.tasks t
                     WHERE t.goal_id = ", $goal, " AND t.task_id IS DISTINCT FROM ", $task,
            " AND t.state = 'planned' AND t.doer IS NULL
                       AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
                       AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d
                                            WHERE d.goal_id = t.goal_id AND d.state = 'done')
                       AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open'))
              OR EXISTS (SELECT FROM work.tasks t JOIN work.goals l ON l.task_id = t.task_id AND l.state = 'open'
                     WHERE t.goal_id = ", $goal, " AND t.state = 'planned'))"
        )
    };
}

const BUSY: &str = concat!("SELECT ", busy!("$1", "$2::uuid"));
const IDLE: &str = concat!(
    "SELECT held.todo_id, held.keeper FROM work.todos held
    WHERE held.state = 'open' AND held.shown_at IS NULL AND held.goal_id IS NOT NULL AND NOT ",
    busy!("held.goal_id", "NULL::uuid"),
    " ORDER BY held.created_at, held.todo_id"
);
const RELEASE: &str = "UPDATE work.todos SET shown_at = now() WHERE todo_id = $1 AND state = 'open' AND shown_at IS NULL";
/// Core-raised to-dos touch `changed_at` without resetting `wake_tries`, so no-op wakes still count as stuck.
const RAISED: &str = "UPDATE work.goals SET changed_at = now() WHERE goal_id = $1";
const LINE: &str = "UPDATE work.todos SET line = $2 WHERE todo_id = $1";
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
    WHERE todo_id = $1 RETURNING goal_id";
const ASKED: &str = "SELECT todo_id FROM work.todos
    WHERE keeper = $1 AND what = $3 AND once_key IS NULL AND opened_by = 'agent'
        AND (goal_id IS NULL OR $2::uuid IS NULL OR goal_id = $2)
        AND (task_id IS NULL OR $4::uuid IS NULL OR task_id = $4)
        AND (state = 'open' OR ended_by = 'agent' AND answer IS NULL)
    ORDER BY state = 'open' DESC, state_at DESC, todo_id LIMIT 1";
const DUE: &str = "UPDATE work.todos SET due = coalesce($2::text::date, due) WHERE todo_id = $1";
const STATE: &str =
    "SELECT state, options, recommend, goal_id, judgement FROM work.todos WHERE todo_id = $1";
const IS_ITEM: &str = "SELECT EXISTS (SELECT FROM work.items WHERE item_id = $1)";
const RECOMMENDED: &str = "SELECT todo_id, recommend FROM work.todos
    WHERE goal_id = $1 AND todo_id <> $2 AND state = 'open' AND recommend <> '' AND NOT judgement
    ORDER BY created_at, todo_id";
const HELD: &str = "SELECT w.todo_id, w.what, w.goal_id, g.title, t.n
    FROM work.todos w LEFT JOIN work.goals g ON g.goal_id = w.goal_id LEFT JOIN work.tasks t ON t.task_id = w.task_id
    WHERE w.keeper = $1 AND w.state = 'open' AND w.once_key IS NULL AND w.opened_by = 'agent'
        AND cardinality(w.options) > 0 AND w.options @> $2 AND w.options <@ $2
    ORDER BY w.created_at, w.todo_id";
const SAME: &str = "SELECT goal_id, task_id, coalesce(same_as, todo_id), judgement FROM work.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'open' AND once_key IS NULL AND opened_by = 'agent'
        AND cardinality(options) > 0 AND options @> $3 AND options <@ $3";
const ADOPT: &str = "UPDATE work.todos
    SET goal_id = coalesce(goal_id, $2), task_id = coalesce(task_id, $3), judgement = judgement OR $4
    WHERE todo_id = $1
        AND (goal_id IS NULL AND $2::uuid IS NOT NULL OR task_id IS NULL AND $3::uuid IS NOT NULL
             OR NOT judgement AND $4)
    RETURNING goal_id";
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
    pub once_key: Option<&'a str>,
    pub options: &'a [String],
    pub due: Option<NaiveDate>,
    pub judgement: bool,
    pub held: bool,
    pub opened_by: OpenedBy,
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

#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    Ended(Vec<TodoId>),
    Unknown,
    NotOpen,
    NotAnOption,
    NoRecommendation,
    Judgement,
    NotEndable,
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

str_enum!(pub enum OpenedBy [Clone, Copy, Debug, PartialEq, Eq] {
    Person => "person",
    Agent => "agent",
});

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

pub async fn todo_approval(
    transaction: &Transaction<'_>,
    todo: TodoId,
    approval: &Value,
) -> Result<(), StoreError> {
    exec(transaction, APPROVAL, &[&todo.0, approval]).await
}

pub async fn todo_open(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    insert(transaction, keeper, new, None).await
}

async fn insert(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
    same_as: Option<TodoId>,
) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let todo = TodoId(Uuid::new_v4());
    let Some(goal) = tx
        .query_opt(
            OPEN,
            &[
                &todo.0,
                &keeper.as_str(),
                &new.goal.map(|g| g.0),
                &new.task.map(|t| t.0),
                &new.what,
                &new.why,
                &new.recommend,
                &new.material,
                &new.once_key,
                &new.options,
                &new.due.map(|d| d.to_string()),
                &new.judgement,
                &same_as.map(|r| r.0),
                &new.opened_by.as_str(),
                &new.held,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(tx, Kind::Todo, todo.0).await?;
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
    transaction: &Transaction<'_>,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    query_map(
        transaction,
        DUE_HELD,
        &[&SystemTime::from(at), &zone],
        kept_row,
    )
    .await
}

pub async fn todos_idle(
    transaction: &Transaction<'_>,
) -> Result<Vec<(TodoId, AgentId)>, StoreError> {
    query_map(transaction, IDLE, &[], kept_row).await
}

pub async fn goal_busy(
    transaction: &Transaction<'_>,
    goal: GoalId,
    task: Option<TaskId>,
) -> Result<bool, StoreError> {
    query_col(transaction, BUSY, &[&goal.0, &task.map(|t| t.0)]).await
}

pub async fn todo_show(
    transaction: &Transaction<'_>,
    todo: TodoId,
    at: DateTime<Utc>,
    zone: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(
        transaction,
        SHOW,
        &[&SystemTime::from(at), &zone, &todo.0],
        Kind::Todo,
        todo.0,
    )
    .await
}

pub async fn todo_release(transaction: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    lock_exec_event(transaction, RELEASE, &[&todo.0], Kind::Todo, todo.0).await
}

pub async fn todo_held(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    options: &[String],
) -> Result<Vec<Held>, StoreError> {
    if options.is_empty() {
        return Ok(Vec::new());
    }
    // Lock so a following open in this transaction sees any concurrent session's open.
    lock(transaction).await?;
    query_map(transaction, HELD, &[&keeper.as_str(), &options], |row| {
        Held {
            todo: TodoId(row.get(0)),
            what: row.get(1),
            goal: row
                .get::<_, Option<Uuid>>(2)
                .map(|g| (GoalId(g), row.get(3))),
            task: row.get(4),
        }
    })
    .await
}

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
    let (goal, task) = (new.goal.map(|g| g.0), new.task.map(|t| t.0));
    let agrees = |held: Option<Uuid>, named: Option<Uuid>| {
        held.is_none() || named.is_none() || held == named
    };
    if !(agrees(row.get(0), goal) && agrees(row.get(1), task)) {
        let opened = insert(transaction, keeper, new, Some(TodoId(row.get(2)))).await?;
        return Ok(Same::Opened(
            opened.expect("a to-do with no once key always opens"),
        ));
    }
    if let Some(goal) = query_opt_col(
        transaction,
        ADOPT,
        &[&same_as.0, &goal, &task, &new.judgement],
    )
    .await?
    {
        emit(transaction, Kind::Todo, same_as.0, goal).await?;
    }
    Ok(Same::Merged(same_as))
}

pub async fn todo_line(
    transaction: &Transaction<'_>,
    todo: TodoId,
    line: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(transaction, LINE, &[&todo.0, &line], Kind::Todo, todo.0).await
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reopened {
    Open,
    Unknown,
    Refused,
}

pub async fn todo_reopen(
    transaction: &Transaction<'_>,
    todo: TodoId,
) -> Result<Reopened, StoreError> {
    lock(transaction).await?;
    let Some(goal) = query_opt_col::<Option<Uuid>>(transaction, REOPEN, &[&todo.0]).await? else {
        return Ok(if exists(transaction, ROW, &[&todo.0]).await? {
            Reopened::Refused
        } else {
            Reopened::Unknown
        });
    };
    emit(transaction, Kind::Todo, todo.0, goal).await?;
    Ok(Reopened::Open)
}

/// Closes an open to-do. Secret question answers are never stored; goal decisions keep the agent's line beside any
/// stored person words so a person's sentence alone never stands as an agent decision.
pub async fn todo_close(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: Option<&str>,
    ended_by: EndedBy,
    note: Option<&str>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let secret = query_opt_col::<Option<String>>(transaction, ONCE_KEY, &[&todo.0])
        .await?
        .flatten()
        .as_deref()
        .and_then(crate::ask::todo::secret)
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
    if matches!(ended_by, EndedBy::Person)
        && let Some(words) = answer.filter(|w| !w.is_empty())
        && let Some(once_key) = row.get::<_, Option<&str>>(3)
    {
        crate::ask::todo::answered(transaction, once_key, row.get(4), words).await?;
    }
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        let goal = GoalId(goal);
        touch(transaction, goal).await?;
        if let Some((origin, message)) = ended_by.decides() {
            let said = match (note, stored) {
                (Some(n), Some(w)) => format!("{n} (the person: {w})"),
                (n, a) => n.or(a).unwrap_or_default().to_owned(),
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

pub async fn todo_revise(
    transaction: &Transaction<'_>,
    todo: TodoId,
    revision: Revision<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(goal) = query_opt_col(
        transaction,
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
    emit(transaction, Kind::Todo, todo.0, goal).await?;
    Ok(true)
}

pub async fn todo_ask_again(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    lock(transaction).await?;
    let Some(id) = query_opt_col(
        transaction,
        ASKED,
        &[
            &keeper.as_str(),
            &new.goal.map(|g| g.0),
            &new.what,
            &new.task.map(|t| t.0),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let todo = TodoId(id);
    // The trailing revise emits the event and marks the adopted goal changed.
    exec(
        transaction,
        ADOPT,
        &[
            &todo.0,
            &new.goal.map(|g| g.0),
            &new.task.map(|t| t.0),
            &new.judgement,
        ],
    )
    .await?;
    exec(
        transaction,
        DUE,
        &[&todo.0, &new.due.map(|d| d.to_string())],
    )
    .await?;
    todo_revise(
        transaction,
        todo,
        Revision {
            what: new.what,
            why: new.why,
            recommend: new.recommend,
            material: new.material,
            options: new.options,
        },
    )
    .await?;
    Ok(Some(todo))
}

pub async fn todo_answer(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: Answer<'_>,
) -> Result<Answered, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(STATE, &[&todo.0]).await? else {
        return Ok(if query_col(transaction, IS_ITEM, &[&todo.0]).await? {
            Answered::NotOpen
        } else {
            Answered::Unknown
        });
    };
    if row.get::<_, &str>(0) != "open" {
        return Ok(Answered::NotOpen);
    }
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
        Answer::Option(opt) if !options.iter().any(|offered| offered == opt) => {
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

async fn person_close(
    tx: &Transaction<'_>,
    todo: TodoId,
    answer: &str,
    rest: bool,
    ended: &mut Vec<TodoId>,
) -> Result<(), StoreError> {
    let group = tx.query(GROUP, &[&todo.0, &rest]).await?;
    for closing in std::iter::once(todo).chain(group.iter().map(|r| TodoId(r.get(0)))) {
        if todo_close(tx, closing, Some(answer), EndedBy::Person, None).await? {
            ended.push(closing);
        }
    }
    Ok(())
}
