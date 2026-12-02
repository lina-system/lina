//! A wait is what a character waits for, on the person or on an outside party: open until someone ends it.

use chrono::NaiveDate;
use uuid::Uuid;

use super::{GoalId, Kind, TaskId, WaitId, event, lock, touch};
use crate::store::{AgentId, StoreError, Transaction};

/// A wait on a task belongs to the task's goal, whatever goal the caller named; the conflict on waits_once refuses a
/// second open wait with its key.
const OPEN: &str = "INSERT INTO work.waits (wait_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           awaited, once_key, options, due)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM work.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9, $10,
            $11, $12::text::date)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";

/// A wait the core raised is no change of the goal's session, so it ends no run of wakes that changed nothing.
const RAISED: &str = "UPDATE work.goals SET changed_at = now() WHERE goal_id = $1";

const CLOSE: &str =
    "UPDATE work.waits SET state = 'done', answer = $2, ended_by = $3, state_at = now()
    WHERE wait_id = $1 AND state = 'open'
    RETURNING goal_id";

const REVISE: &str =
    "UPDATE work.waits SET what = $2, why = $3, recommend = $4, material = $5, options = $6,
        state = 'open', answer = NULL, ended_by = NULL, state_at = now()
    WHERE wait_id = $1
    RETURNING goal_id";

const STATE: &str = "SELECT state, options, recommend, goal_id FROM work.waits WHERE wait_id = $1";

const IS_ITEM: &str = "SELECT EXISTS (SELECT FROM work.items WHERE item_id = $1)";

/// The other open waits of a goal that carry a recommendation, oldest first.
const RECOMMENDED: &str = "SELECT wait_id, recommend FROM work.waits
    WHERE goal_id = $1 AND wait_id <> $2 AND state = 'open' AND recommend <> ''
    ORDER BY created_at, wait_id";

#[derive(Clone, Copy, Debug)]
pub struct NewWait<'a> {
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    /// Who is awaited: the person when None, else an outside party the person tracks.
    pub awaited: Option<&'a str>,
    /// The core's key for a wait it raises, so it never holds two open for one cause.
    pub once_key: Option<&'a str>,
    /// The answers the agent offers; empty for a plain to-do. `recommend` must be one of them when both are set.
    pub options: &'a [String],
    pub due: Option<NaiveDate>,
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

/// The person's answer to a wait: one of its options, their own words, or every recommendation of its goal.
#[derive(Clone, Copy, Debug)]
pub enum Answer<'a> {
    Option(&'a str),
    Text(&'a str),
    Rest,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    /// The waits it ended, the one in the path first.
    Ended(Vec<WaitId>),
    /// No goal, task or wait has the id.
    Unknown,
    /// The id is a goal, a task or a wait that has ended.
    NotOpen,
    /// The option is not one the wait offers.
    NotAnOption,
    /// `Rest` on a wait with no recommendation.
    NoRecommendation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndedBy {
    Person,
    Agent,
    Core,
}

impl EndedBy {
    fn as_str(self) -> &'static str {
        match self {
            EndedBy::Person => "person",
            EndedBy::Agent => "agent",
            EndedBy::Core => "core",
        }
    }
}

/// Opens a wait kept by `keeper`; None when an open wait already holds its `once_key`.
pub async fn wait_open(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewWait<'_>,
) -> Result<Option<WaitId>, StoreError> {
    lock(transaction).await?;
    let wait = WaitId(Uuid::new_v4());
    let Some(row) = transaction
        .query_opt(
            OPEN,
            &[
                &wait.0,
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
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Wait, wait.0).await?;
    match (row.get::<_, Option<Uuid>>(0), new.once_key) {
        (Some(goal), None) => touch(transaction, GoalId(goal)).await?,
        (Some(goal), Some(_)) => {
            transaction.execute(RAISED, &[&goal]).await?;
        }
        (None, _) => {}
    }
    Ok(Some(wait))
}

/// Ends an open wait with the answer and who ended it.
pub async fn wait_close(
    transaction: &Transaction<'_>,
    wait: WaitId,
    answer: &str,
    ended_by: EndedBy,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(CLOSE, &[&wait.0, &answer, &ended_by.as_str()])
        .await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Wait, wait.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(true)
}

/// Changes the wait in place and leaves it open, so its id and its card stay; an ended wait opens again with no answer.
/// False when no wait has the id.
pub async fn wait_revise(
    transaction: &Transaction<'_>,
    wait: WaitId,
    revision: Revision<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(
            REVISE,
            &[
                &wait.0,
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
    event(transaction, Kind::Wait, wait.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(true)
}

/// Ends the open wait with the person's answer, each wait it ends as the person's. `Rest` also ends every other open
/// wait of the goal that has a recommendation, each with its own, so the answer to one wait can release others.
pub async fn wait_answer(
    transaction: &Transaction<'_>,
    wait: WaitId,
    answer: Answer<'_>,
) -> Result<Answered, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(STATE, &[&wait.0]).await? else {
        let known: bool = transaction.query_one(IS_ITEM, &[&wait.0]).await?.get(0);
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
        Answer::Rest if recommend.is_empty() => return Ok(Answered::NoRecommendation),
        Answer::Option(words) | Answer::Text(words) => words,
        Answer::Rest => recommend,
    };
    wait_close(transaction, wait, closing, EndedBy::Person).await?;
    let mut ended = vec![wait];
    if let (Answer::Rest, Some(goal)) = (answer, row.get::<_, Option<Uuid>>(3)) {
        for other in transaction.query(RECOMMENDED, &[&goal, &wait.0]).await? {
            let other_wait = WaitId(other.get(0));
            wait_close(transaction, other_wait, other.get(1), EndedBy::Person).await?;
            ended.push(other_wait);
        }
    }
    Ok(Answered::Ended(ended))
}
