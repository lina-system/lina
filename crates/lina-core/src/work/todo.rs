//! A to-do is what the person does (something they wrote, or a decision, an answer or an approval an agent needs from
//! them), with a keeper agent that reminds them: open until someone ends it.

use chrono::NaiveDate;
use uuid::Uuid;

use super::{Decision, GoalId, Kind, Origin, TaskId, TodoId, decision_add, event, lock, touch};
use crate::store::{AgentId, StoreError, Transaction};

/// A to-do on a task belongs to the task's goal, whatever goal the caller named; the conflict on todos_once refuses a
/// second open to-do with its key.
const OPEN: &str = "INSERT INTO work.todos (todo_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           awaited, once_key, options, due, judgement)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM work.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9, $10,
            $11, $12::text::date, $13)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";

/// A to-do the core raised is no change of the goal's session, so it ends no run of wakes that changed nothing.
const RAISED: &str = "UPDATE work.goals SET changed_at = now() WHERE goal_id = $1";

/// The sentence of a to-do the core just raised. It belongs to that raise, so it does not reset `wake_tries` the way
/// `line_set` does: a line the session writes is a change, and this one is not.
const LINE: &str = "UPDATE work.todos SET line = $2 WHERE todo_id = $1 RETURNING todo_id";

const CLOSE: &str =
    "UPDATE work.todos SET state = 'done', answer = $2, ended_by = $3, state_at = now()
    WHERE todo_id = $1 AND state = 'open'
    RETURNING goal_id, what, judgement";

const REOPEN: &str =
    "UPDATE work.todos SET state = 'open', answer = NULL, ended_by = NULL, state_at = now()
    WHERE todo_id = $1 AND state = 'done' AND ended_by = 'person'
    RETURNING goal_id";

const ROW: &str = "SELECT state FROM work.todos WHERE todo_id = $1";

const REVISE: &str =
    "UPDATE work.todos SET what = $2, why = $3, recommend = $4, material = $5, options = $6,
        state = 'open', answer = NULL, ended_by = NULL, state_at = now()
    WHERE todo_id = $1
    RETURNING goal_id";

const STATE: &str =
    "SELECT state, options, recommend, goal_id, judgement FROM work.todos WHERE todo_id = $1";

const IS_ITEM: &str = "SELECT EXISTS (SELECT FROM work.items WHERE item_id = $1)";

/// The other open to-dos of a goal that carry a recommendation and are no judgements, oldest first.
const RECOMMENDED: &str = "SELECT todo_id, recommend FROM work.todos
    WHERE goal_id = $1 AND todo_id <> $2 AND state = 'open' AND recommend <> '' AND NOT judgement
    ORDER BY created_at, todo_id";

/// Two open to-dos are the same decision when one agent keeps both, outside any `once_key`, and they ask the same `what`
/// with the same options. An open reuses one only when neither names another goal or another task than it: a task holds
/// only on a to-do that names it.
const TWIN: &str = "SELECT todo_id FROM work.todos
    WHERE keeper = $1 AND what = $2 AND options = $3 AND cardinality(options) > 0 AND once_key IS NULL
        AND state = 'open' AND (goal_id IS NULL OR $4::uuid IS NULL OR goal_id = $4)
        AND (task_id IS NULL OR $5::uuid IS NULL OR task_id = $5)
    ORDER BY goal_id IS NOT DISTINCT FROM $4 DESC, task_id IS NOT DISTINCT FROM $5 DESC, created_at, todo_id
    LIMIT 1";

/// The twin a goal's open finds outside any goal becomes that goal's, on its task, and a judgement opened again stays
/// one, so `rest` never ends it. No row when nothing changes.
const ADOPT: &str = "UPDATE work.todos
    SET goal_id = coalesce(goal_id, $2), task_id = coalesce(task_id, $3), judgement = judgement OR $4
    WHERE todo_id = $1
        AND (goal_id IS NULL AND $2::uuid IS NOT NULL OR task_id IS NULL AND $3::uuid IS NOT NULL
             OR NOT judgement AND $4)
    RETURNING goal_id";

/// The other open to-dos that are the same decision as this one, judgements left out when $2 is true. A to-do on
/// another task is no twin: each task waits for its own answer.
const TWINS: &str =
    "SELECT twin.todo_id FROM work.todos twin JOIN work.todos todo ON todo.todo_id = $1
    WHERE twin.todo_id <> todo.todo_id AND twin.keeper = todo.keeper AND twin.what = todo.what
        AND twin.options = todo.options AND cardinality(todo.options) > 0
        AND twin.once_key IS NULL AND todo.once_key IS NULL AND twin.state = 'open'
        AND (twin.goal_id IS NULL OR todo.goal_id IS NULL OR twin.goal_id = todo.goal_id)
        AND (twin.task_id IS NULL OR todo.task_id IS NULL OR twin.task_id = todo.task_id)
        AND NOT (twin.judgement AND $2)
    ORDER BY twin.created_at, twin.todo_id";

#[derive(Clone, Copy, Debug)]
pub struct NewTodo<'a> {
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    /// What the person does for the to-do: the person when None, else the named thing the person tracks.
    pub awaited: Option<&'a str>,
    /// The core's key for a to-do it raises, so it never holds two open for one cause.
    pub once_key: Option<&'a str>,
    /// The answers the agent offers; empty for a plain to-do. `recommend` must be one of them when both are set.
    pub options: &'a [String],
    pub due: Option<NaiveDate>,
    /// A decision on the person's ground, which only their own answer to it ends: `Answer::Rest` does not.
    pub judgement: bool,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndedBy {
    Person,
    /// `word` is the person's message in the turn the agent ended the to-do in.
    Agent {
        word: Option<i64>,
    },
    Core,
}

impl EndedBy {
    fn as_str(self) -> &'static str {
        match self {
            EndedBy::Person => "person",
            EndedBy::Agent { .. } => "agent",
            EndedBy::Core => "core",
        }
    }

    /// Whose decision the answer is and the message that holds it; None when it is nobody's.
    fn decides(self) -> Option<(Origin, Option<i64>)> {
        match self {
            EndedBy::Person => Some((Origin::Person, None)),
            EndedBy::Agent { word: Some(word) } => Some((Origin::Person, Some(word))),
            EndedBy::Agent { word: None } => Some((Origin::Agent, None)),
            EndedBy::Core => None,
        }
    }
}

/// Opens a to-do kept by `keeper`; None when an open to-do already holds its `once_key`.
pub async fn todo_open(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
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
                &new.awaited.unwrap_or("person"),
                &new.once_key,
                &new.options,
                &new.due.map(|due| due.to_string()),
                &new.judgement,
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

/// The open to-do of `keeper` that is the same decision as `new`, if one is: of `new`'s goal, else of no goal, and of
/// any goal when `new` has none; on `new`'s task, else on no task, and on any task when `new` has none. A goal's open makes a twin of no goal the goal's, on its task; a judgement's open makes
/// it a judgement.
pub async fn todo_twin(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
) -> Result<Option<TodoId>, StoreError> {
    lock(transaction).await?;
    let (goal, task) = (new.goal.map(|goal| goal.0), new.task.map(|task| task.0));
    let Some(row) = transaction
        .query_opt(
            TWIN,
            &[&keeper.as_str(), &new.what, &new.options, &goal, &task],
        )
        .await?
    else {
        return Ok(None);
    };
    let twin = TodoId(row.get(0));
    if let Some(row) = transaction
        .query_opt(ADOPT, &[&twin.0, &goal, &task, &new.judgement])
        .await?
    {
        event(transaction, Kind::Todo, twin.0).await?;
        if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
            touch(transaction, GoalId(goal)).await?;
        }
    }
    Ok(Some(twin))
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
    /// It is open, or an answer or the core ended it.
    Refused,
}

/// Opens again a to-do the person ended. The answer and who ended it are cleared, and the change is one `todo` event.
/// A to-do of a goal marks that goal changed, as closing it did.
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

/// Ends an open to-do with the answer and who ended it. On a goal, the person's or an agent's answer is also a decision
/// of the goal.
pub async fn todo_close(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: &str,
    ended_by: EndedBy,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(CLOSE, &[&todo.0, &answer, &ended_by.as_str()])
        .await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Todo, todo.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        let goal = GoalId(goal);
        touch(transaction, goal).await?;
        if let Some((origin, message)) = ended_by.decides() {
            let sentence = format!("{} -> {answer}", row.get::<_, &str>(1));
            let decision = Decision {
                sentence: &sentence,
                origin,
                tier: row.get::<_, bool>(2).then_some(3),
                todo: Some(todo),
                message,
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

/// Ends the open to-do with the person's answer, each to-do it ends as the person's, with every open to-do that is the
/// same decision. `Rest` also ends every other open to-do of the goal that has a recommendation, each with its own and
/// with its twins, so the answer to one to-do can release others.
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

/// Ends the to-do as the person's and every open to-do that is the same decision with the same answer, adding each one
/// it ends to `ended`. A `Rest` answer ends no judgement twin.
async fn person_close(
    transaction: &Transaction<'_>,
    todo: TodoId,
    answer: &str,
    rest: bool,
    ended: &mut Vec<TodoId>,
) -> Result<(), StoreError> {
    let twins = transaction.query(TWINS, &[&todo.0, &rest]).await?;
    for closing in std::iter::once(todo).chain(twins.iter().map(|twin| TodoId(twin.get(0)))) {
        if todo_close(transaction, closing, answer, EndedBy::Person).await? {
            ended.push(closing);
        }
    }
    Ok(())
}
