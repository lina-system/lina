//! The rules with no model turn (build 3 design on lina#1306). [`pass`] reads the rows and applies an ordered rule
//! table to each goal that is open or stopped; every action is guarded by state, so running it again changes nothing,
//! and no rule calls the model. It only admits the goal session's turns, which the caller runs.

use tokio_postgres::Row;

use crate::events;
use crate::goal::{self, Goal};
use crate::judge;
use crate::point;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::turn::{self, Turn};
use crate::work::{self, GoalId, NewRun, NewTodo, Reading, StartedBy, TaskId};

/// The goals a pass drives, oldest first.
const GOALS: &str = "SELECT goal_id, agent, conversation_id, title, state, wakes FROM work.goals
    WHERE state IN ('open', 'stopped')
    ORDER BY created_at, goal_id";

/// A turn of the goal's conversation that has not ended.
const PENDING: &str = "SELECT EXISTS (SELECT FROM memory.turns
    WHERE conversation_id = $1 AND state IN ('queued', 'running'))";

/// Runs count as the digest counts them: the ones that moved since the goal last opened.
const RUNS: &str = "SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
    WHERE g.goal_id = $1 AND r.state_at >= g.state_at";

const LIVE: &str = "SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('queued', 'running')";

/// Each planned task whose last run the core rejected for another cause than a lost machine, while the core's
/// rejections since the last run the plan or the goal's agent started are within `$2` and the task's attempts below
/// `$3`. As in [`READY`], no open to-do names it: the follow-up waits for the person's answer, which its brief carries.
const FOLLOW_UPS: &str = "SELECT t.task_id, t.brief, t.tool, r.cause, r.memo
    FROM work.tasks t
    JOIN LATERAL (SELECT * FROM work.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r ON true
    WHERE t.goal_id = $1 AND t.state = 'planned'
      AND r.state = 'rejected' AND r.judged_by = 'core' AND r.cause <> 'lost'
      AND (SELECT count(*) FROM work.runs f
           WHERE f.task_id = t.task_id AND f.state = 'rejected' AND f.judged_by = 'core' AND f.cause <> 'lost'
             AND f.attempt >= (SELECT coalesce(max(o.attempt), 0) FROM work.runs o
                               WHERE o.task_id = t.task_id AND o.started_by <> 'rule')) <= $2
      AND (SELECT count(*) FROM work.runs a WHERE a.task_id = t.task_id AND a.cause <> 'lost') < $3
      AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
    ORDER BY t.n";

/// The tasks ready to start, in plan order. Mirrors `ready` of the view work.goal_stand: planned, never had a run,
/// every task in its `after` list done, and no open to-do names it.
const READY: &str = "SELECT t.task_id, t.brief, t.tool FROM work.tasks t
    WHERE t.goal_id = $1 AND t.state = 'planned'
      AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
    ORDER BY t.n";

/// A to-do of the goal answered since its session last read the record: ended by the person after the session's last
/// turn was admitted, since that turn's digest did not carry it, or by an agent after that turn ended, since an agent's
/// close inside the turn is the session's own. The core's own ends never count.
const ANSWERED: &str = "SELECT EXISTS (SELECT FROM work.todos w,
        (SELECT coalesce(max(created_at), '-infinity') AS admitted,
                coalesce(max(coalesce(ended_at, created_at)), '-infinity') AS ended
         FROM memory.turns WHERE conversation_id = $2) t
    WHERE w.goal_id = $1 AND w.state = 'done'
      AND (w.ended_by = 'person' AND w.state_at > t.admitted OR w.ended_by = 'agent' AND w.state_at > t.ended))";

/// Why the goal session's last turn that failed failed.
const FAILED: &str =
    "SELECT error FROM memory.turns WHERE conversation_id = $1 AND state = 'failed'
    ORDER BY seq DESC LIMIT 1";

/// The person's answers on a task: its to-dos that are done.
const ANSWERS: &str = "SELECT '- ' || what || ' -> ' || answer FROM work.todos
    WHERE task_id = $1 AND state = 'done'
    ORDER BY created_at, todo_id";

/// The skills the task names, written into the run's brief.
const SKILLS: &str = "SELECT skills FROM work.tasks WHERE task_id = $1";

const SAID: &str = "the person said something about this goal";

const ANSWER: &str = "a to-do of this goal, which is stopped, was answered";

const STUCK: &str = "its session made no progress in three tries";

pub(crate) struct Limits {
    /// Runs of one goal queued or running at once.
    pub live: i64,
    /// Runs of one task whose cause is not `lost`.
    pub attempts: i64,
    /// Runs the core queues by itself after its own rejection.
    pub follow_ups: i64,
    /// Runs of one goal since it last opened.
    pub runs: i64,
    /// Wakes of one goal's session since it last opened.
    pub wakes: i32,
    /// Wakes in a row for the person's words that did not complete, before the driver stops waking for them.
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

/// The run a new run of the same task follows.
pub(crate) struct Rejected<'a> {
    pub cause: &'a str,
    pub result: Option<&'a str>,
}

/// A run's brief: `base` (the task's own or a retry's), then the person's answers on the task, then the skills the
/// task names, then for a run that follows a rejected one its cause and result.
pub(crate) async fn brief(
    transaction: &Transaction<'_>,
    task: TaskId,
    base: &str,
    rejected: Option<Rejected<'_>>,
) -> Result<String, StoreError> {
    let mut brief = base.to_owned();
    let answers: Vec<String> = transaction
        .query(ANSWERS, &[&task.0])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    if !answers.is_empty() {
        brief += &format!("\n\nThe person's answers:\n{}", answers.join("\n"));
    }
    let skills: Vec<String> = transaction.query_one(SKILLS, &[&task.0]).await?.get(0);
    if !skills.is_empty() {
        brief += &format!("\n\nSkills: {}", skills.join(", "));
    }
    if let Some(rejected) = rejected {
        brief += &format!("\n\nThe last run was rejected: {}", rejected.cause);
        if let Some(result) = rejected.result {
            brief += &format!("\n\nIts result:\n{result}");
        }
    }
    Ok(brief)
}

/// The goal's runs on their way, queued or running, which [`LIMITS`] `live` caps.
pub(crate) async fn live(transaction: &Transaction<'_>, goal: GoalId) -> Result<i64, StoreError> {
    Ok(transaction.query_one(LIVE, &[&goal.0]).await?.get(0))
}

/// One pass: the checking runs are checked (rule 1), then each goal that is open or stopped gets the rules in one
/// transaction of its agent. Returns the turns it admitted, for the caller to run in their conversations' queues. An
/// error in one goal is reported and the pass moves on.
pub async fn pass(store: &Store) -> Vec<Turn> {
    judge::drive(store).await;
    let goals = store
        .shared(async |transaction| {
            Ok(transaction
                .query(GOALS, &[])
                .await?
                .iter()
                .map(|row| {
                    let goal = Goal {
                        id: GoalId(row.get(0)),
                        agent: AgentId::new(row.get::<_, String>(1)),
                        conversation: row.get(2),
                        title: row.get(3),
                        state: row.get(4),
                    };
                    (goal, row.get::<_, i32>(5))
                })
                .collect::<Vec<_>>())
        })
        .await;
    let goals = match goals {
        Ok(goals) => goals,
        Err(error) => {
            turn::report(&error);
            return Vec::new();
        }
    };
    let mut turns = Vec::new();
    for (goal, wakes) in &goals {
        let driven = store
            .scoped(&goal.agent, async |transaction| {
                drive(transaction, goal, *wakes).await
            })
            .await;
        match driven {
            Ok(admitted) => turns.extend(admitted),
            Err(error) => turn::report(&error),
        }
    }
    turns
}

/// The rules 2 to 7 of one goal, in order, in its agent's transaction; a goal whose agent the core does not serve is
/// left alone.
async fn drive(
    transaction: &Transaction<'_>,
    goal: &Goal,
    wakes: i32,
) -> Result<Option<Turn>, StoreError> {
    // Every work change takes this lock first, so none commits between the rules' reads: a run the core rejects after
    // the follow-up rule read it would otherwise leave the goal's agent the move, and wake a session for nothing.
    transaction.execute(events::LOCK, &[]).await?;
    let Some(row) = turn::agent(transaction, &goal.agent).await? else {
        return Ok(None);
    };
    let pending: bool = transaction
        .query_one(PENDING, &[&goal.conversation])
        .await?
        .get(0);
    // The person's word is the one rule a stopped goal gets, so it can resume it: what they said about it elsewhere,
    // or an answer to its to-do, through the record or in the chat. Words whose turn failed come again, but this wake
    // counts none, so `tries` bounds it.
    if !pending && goal::untold(transaction, goal).await? {
        return Ok(Some(goal::admit_wake(transaction, goal, &row, SAID).await?));
    }
    if goal.state != "open" {
        let answered: bool = transaction
            .query_one(ANSWERED, &[&goal.id.0, &goal.conversation])
            .await?
            .get(0);
        if !pending && answered {
            return Ok(Some(
                goal::admit_wake(transaction, goal, &row, ANSWER).await?,
            ));
        }
        return Ok(None);
    }
    if limited(transaction, goal, &row, wakes).await? {
        return Ok(None);
    }
    let mut live = live(transaction, goal.id).await?;
    for follow_up in transaction
        .query(
            FOLLOW_UPS,
            &[&goal.id.0, &LIMITS.follow_ups, &LIMITS.attempts],
        )
        .await?
    {
        if live >= LIMITS.live {
            break;
        }
        let rejected = Rejected {
            cause: follow_up.get(3),
            result: follow_up.get(4),
        };
        if queue(transaction, &follow_up, StartedBy::Rule, Some(rejected)).await? {
            live += 1;
        }
    }
    for ready in transaction.query(READY, &[&goal.id.0]).await? {
        if live >= LIMITS.live {
            break;
        }
        if queue(transaction, &ready, StartedBy::Plan, None).await? {
            live += 1;
        }
    }
    let stand = work::stand(transaction, goal.id)
        .await?
        .expect("a goal of the pass has a reading");
    match stand.reading {
        Reading::Running if !pending => {
            if work::goal_wake(transaction, goal.id).await? {
                let why = stand.detail.join("; ");
                return Ok(Some(goal::admit_wake(transaction, goal, &row, &why).await?));
            }
        }
        // The third wake reads stuck while it runs; only its end tells whether it changed nothing. The to-do ends no
        // run of wakes, so the goal is not woken again until the person's answer changes it.
        Reading::Stuck if !pending => {
            let stuck = format!("stuck:{}", goal.id.0);
            let failed: Option<String> = transaction
                .query_opt(FAILED, &[&goal.conversation])
                .await?
                .and_then(|row| row.get(0));
            let why = failed
                .filter(|error| !error.is_empty())
                .unwrap_or_else(|| "three wakes changed nothing".to_owned());
            let what = format!("{} is stuck: {STUCK}", goal.title);
            let recommend = "Tell it what to change, or stop the goal";
            ask(transaction, goal, &row, &what, &why, recommend, &stuck).await?;
        }
        _ => {}
    }
    Ok(None)
}

/// Stops a goal past its runs or its wakes and asks the person whether it should go on. True when the goal is past one.
async fn limited(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    wakes: i32,
) -> Result<bool, StoreError> {
    let runs: i64 = transaction.query_one(RUNS, &[&goal.id.0]).await?.get(0);
    let why = if runs >= LIMITS.runs {
        format!("it used its {} runs", LIMITS.runs)
    } else if wakes >= LIMITS.wakes {
        format!("it used its {} wakes", LIMITS.wakes)
    } else {
        return Ok(false);
    };
    if work::goal_stop(transaction, goal.id, &why).await? {
        let what = format!("{} stopped: {why}", goal.title);
        let key = format!("limit:{}", goal.id.0);
        let recommend = "Say whether it should go on";
        ask(transaction, goal, row, &what, &why, recommend, &key).await?;
    }
    Ok(true)
}

/// Queues the next run of the task in `task` (its id, brief and tool); false when the record refused it.
async fn queue(
    transaction: &Transaction<'_>,
    task: &Row,
    started_by: StartedBy,
    rejected: Option<Rejected<'_>>,
) -> Result<bool, StoreError> {
    let id = TaskId(task.get(0));
    let brief = brief(transaction, id, task.get(1), rejected).await?;
    let new = NewRun {
        brief: &brief,
        started_by,
        tool: task.get(2),
    };
    Ok(work::run_queue(transaction, id, new).await?.is_some())
}

/// Raises one to-do on the person about the goal, kept by its agent, with its card in the agent's chat; an open to-do
/// with the same key holds it back, so the person is asked once.
async fn ask(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    what: &str,
    why: &str,
    recommend: &str,
    key: &str,
) -> Result<(), StoreError> {
    let new = NewTodo {
        goal: Some(goal.id),
        task: None,
        what,
        why,
        recommend,
        material: "",
        awaited: None,
        once_key: Some(key),
        options: &[],
        due: None,
    };
    if let Some(todo) = work::todo_open(transaction, &goal.agent, new).await? {
        let chat = turn::app_conversation(transaction, &goal.agent, row).await?;
        point::card(transaction, chat, todo.0).await?;
    }
    Ok(())
}
