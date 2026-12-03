//! The goal driver's rules (build 3 design on lina#1306). [`pass`] reads the rows and applies an ordered rule table to
//! each goal that is open or stopped; every action is guarded by state, so running it again changes nothing, and no
//! rule calls the model. It admits the goal session's turns, which the caller runs. The sentence of a to-do from the
//! stuck rule or the limits rule is not a turn: [`phrase`] makes one request after that to-do has committed.

use tokio_postgres::Row;

use crate::events;
use crate::goal::{self, Goal};
use crate::judge;
use crate::model::{self, Model};
use crate::point;
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::turn::{self, Turn};
use crate::work::{self, GoalId, NewRun, NewTodo, Reading, StartedBy, TaskId, TodoId};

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

const SAID: &str = "the person said something about this goal";

const ANSWER: &str = "a to-do of this goal, which is stopped, was answered";

/// What the caller asks the goal's agent to say about a to-do this pass opened.
pub(crate) struct Say {
    pub todo: TodoId,
    pub agent: AgentId,
    pub title: String,
    pub state: &'static str,
    pub cause: String,
    pub recommend: &'static str,
}

/// One goal's outcome: a turn to run, a sentence to ask for, neither, or both never.
struct Driven {
    turn: Option<Turn>,
    say: Option<Say>,
}

impl Driven {
    fn turn(turn: Turn) -> Self {
        Self {
            turn: Some(turn),
            say: None,
        }
    }

    fn say(say: Option<Say>) -> Self {
        Self { turn: None, say }
    }

    fn none() -> Self {
        Self {
            turn: None,
            say: None,
        }
    }
}

/// A goal inside both limits, or past one. `Past` carries the sentence when this pass opened the to-do.
enum Bound {
    Within,
    Past(Option<Say>),
}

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

/// A run's brief: `base` (the task's own or a retry's), then the person's answers on the task, then for a run that
/// follows a rejected one its cause and result.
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
/// transaction of its agent. Returns the turns it admitted, for the caller to run in their conversations' queues, and
/// the sentences to ask for after those transactions commit. An error in one goal is reported and the pass moves on.
pub async fn pass(store: &Store) -> (Vec<Turn>, Vec<Say>) {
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
            return (Vec::new(), Vec::new());
        }
    };
    let mut turns = Vec::new();
    let mut says = Vec::new();
    for (goal, wakes) in &goals {
        let driven = store
            .scoped(&goal.agent, async |transaction| {
                drive(transaction, goal, *wakes).await
            })
            .await;
        match driven {
            Ok(driven) => {
                turns.extend(driven.turn);
                says.extend(driven.say);
            }
            Err(error) => turn::report(&error),
        }
    }
    (turns, says)
}

/// The rules 2 to 7 of one goal, in order, in its agent's transaction; a goal whose agent the core does not serve is
/// left alone.
async fn drive(
    transaction: &Transaction<'_>,
    goal: &Goal,
    wakes: i32,
) -> Result<Driven, StoreError> {
    // Every work change takes this lock first, so none commits between the rules' reads: a run the core rejects after
    // the follow-up rule read it would otherwise leave the goal's agent the move, and wake a session for nothing.
    transaction.execute(events::LOCK, &[]).await?;
    let Some(row) = turn::agent(transaction, &goal.agent).await? else {
        return Ok(Driven::none());
    };
    let pending: bool = transaction
        .query_one(PENDING, &[&goal.conversation])
        .await?
        .get(0);
    // The person's word is the one rule a stopped goal gets, so it can resume it: what they said about it elsewhere,
    // or an answer to its to-do, through the record or in the chat. Words whose turn failed come again, but this wake
    // counts none, so `tries` bounds it.
    if !pending && goal::untold(transaction, goal).await? {
        return Ok(Driven::turn(
            goal::admit_wake(transaction, goal, &row, SAID).await?,
        ));
    }
    if goal.state != "open" {
        let answered: bool = transaction
            .query_one(ANSWERED, &[&goal.id.0, &goal.conversation])
            .await?
            .get(0);
        if !pending && answered {
            return Ok(Driven::turn(
                goal::admit_wake(transaction, goal, &row, ANSWER).await?,
            ));
        }
        return Ok(Driven::none());
    }
    if let Bound::Past(say) = limited(transaction, goal, &row, wakes).await? {
        return Ok(Driven::say(say));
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
                return Ok(Driven::turn(
                    goal::admit_wake(transaction, goal, &row, &why).await?,
                ));
            }
        }
        // The third wake reads stuck while it runs; only its end tells whether it changed nothing. The to-do ends no
        // run of wakes, so the goal is not woken again until the person's answer changes it.
        Reading::Stuck if !pending => {
            return Ok(Driven::say(stuck(transaction, goal, &row).await?));
        }
        _ => {}
    }
    Ok(Driven::none())
}

/// Stops a goal past its runs or its wakes and opens the to-do. [`Bound::Within`] while the goal is inside both.
async fn limited(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    wakes: i32,
) -> Result<Bound, StoreError> {
    let runs: i64 = transaction.query_one(RUNS, &[&goal.id.0]).await?.get(0);
    let cause = if runs >= LIMITS.runs {
        "runs"
    } else if wakes >= LIMITS.wakes {
        "wakes"
    } else {
        return Ok(Bound::Within);
    };
    if !work::goal_stop(transaction, goal.id, cause).await? {
        return Ok(Bound::Past(None));
    }
    let key = format!("limit:{}", goal.id.0);
    let options = ["continue".to_owned(), "stop".to_owned()];
    let asked = TodoAsk {
        state: "stopped",
        cause,
        recommend: "continue",
        options: &options,
        key: &key,
    };
    Ok(Bound::Past(ask(transaction, goal, row, &asked).await?))
}

/// The to-do for a goal that reads stuck. The cause is the latest failed turn's error as recorded, or `no_progress`
/// when that error is missing or empty.
async fn stuck(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
) -> Result<Option<Say>, StoreError> {
    let key = format!("stuck:{}", goal.id.0);
    let failed: Option<String> = transaction
        .query_opt(FAILED, &[&goal.conversation])
        .await?
        .and_then(|row| row.get(0));
    let cause = failed
        .filter(|error| !error.is_empty())
        .unwrap_or_else(|| "no_progress".to_owned());
    let options = ["change".to_owned(), "stop".to_owned()];
    let asked = TodoAsk {
        state: "stuck",
        cause: &cause,
        recommend: "change",
        options: &options,
        key: &key,
    };
    ask(transaction, goal, row, &asked).await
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

/// The data a to-do of rule 3 or 7 carries. One value, so [`ask`] stays under the argument limit.
struct TodoAsk<'a> {
    state: &'static str,
    cause: &'a str,
    recommend: &'static str,
    options: &'a [String],
    key: &'a str,
}

/// Raises one to-do on the person about the goal, kept by its agent, with its card in the agent's chat. The to-do
/// carries the state, the cause and one recommended option; the card has no text. An open to-do with the same key
/// holds it back, so the person is asked once, and only a newly opened to-do is returned for its sentence.
async fn ask(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    asked: &TodoAsk<'_>,
) -> Result<Option<Say>, StoreError> {
    let new = NewTodo {
        goal: Some(goal.id),
        task: None,
        what: asked.state,
        why: asked.cause,
        recommend: asked.recommend,
        material: "",
        awaited: None,
        once_key: Some(asked.key),
        options: asked.options,
        due: None,
    };
    let Some(todo) = work::todo_open(transaction, &goal.agent, new).await? else {
        return Ok(None);
    };
    let chat = turn::app_conversation(transaction, &goal.agent, row).await?;
    point::card(transaction, chat, todo.0).await?;
    Ok(Some(Say {
        todo,
        agent: goal.agent.clone(),
        title: goal.title.clone(),
        state: asked.state,
        cause: asked.cause.to_owned(),
        recommend: asked.recommend,
    }))
}

/// One request, in the goal's agent's voice, for the sentence of a to-do [`pass`] just opened. A failed request or a
/// sentence that is not one line in the language of the goal's title leaves the line empty. The caller does not ask
/// again: the to-do's key is already held.
pub(crate) async fn phrase(services: &turn::Services, say: Say) {
    let loaded = services
        .store
        .scoped(&say.agent, async |transaction| {
            turn::agent(transaction, &say.agent).await
        })
        .await;
    let row = match loaded {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(error) => {
            turn::report(&error);
            return;
        }
    };
    let model: String = row.get("model");
    let effort: String = row.get("reasoning_effort");
    let display_name: String = row.get("display_name");
    let specialty: String = row.get("specialty");
    let persona: String = row.get("persona");
    let system = format!(
        "{}\n\nWrite one sentence for the person about this goal, in the language of the goal's title. \
         Reply with that sentence alone.",
        crate::prompt::goal_system(say.agent.as_str(), &display_name, &specialty, &persona)
    );
    let content = format!(
        "goal: {}\nstate: {}\ncause: {}\nrecommend: {}",
        say.title, say.state, say.cause, say.recommend
    );
    let messages = [model::Message::User {
        content,
        parts: Vec::new(),
    }];
    let conversation = say.todo.0.to_string();
    let request = model::Request {
        model: &model,
        effort: &effort,
        conversation: &conversation,
        system: &system,
        messages: &messages,
        tools: &[],
    };
    let (sender, mut deltas) = tokio::sync::mpsc::channel(32);
    let (completion, ()) = tokio::join!(services.model.complete(request, sender), async {
        while deltas.recv().await.is_some() {}
    });
    let sentence = match completion {
        Ok(completion) => completion.text,
        Err(error) => {
            eprintln!(
                "lina-core: to-do {} keeps no sentence: {}",
                say.todo.0,
                error.into_message()
            );
            return;
        }
    };
    if !fits(&say.title, &sentence) {
        return;
    }
    if let Err(error) = services
        .store
        .scoped(&say.agent, async |transaction| {
            work::todo_line(transaction, say.todo, &sentence).await
        })
        .await
    {
        turn::report(&error);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Hangul,
    Latin,
    Other,
}

enum TitleScript {
    /// The title has no letter, so any one non-empty line is kept.
    None,
    One(Script),
    /// No script is more than half of the title's letters.
    Mixed,
}

fn script(ch: char) -> Script {
    if hangul(ch) {
        Script::Hangul
    } else if latin(ch) {
        Script::Latin
    } else {
        Script::Other
    }
}

fn hangul(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{11FF}'
            | '\u{3130}'..='\u{318F}'
            | '\u{A960}'..='\u{A97F}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{D7B0}'..='\u{D7FF}'
    )
}

fn latin(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(
            ch,
            '\u{00C0}'..='\u{00D6}' | '\u{00D8}'..='\u{00F6}' | '\u{00F8}'..='\u{024F}'
        )
}

fn title_script(title: &str) -> TitleScript {
    let mut hangul = 0;
    let mut latin = 0;
    let mut other = 0;
    for ch in title.chars().filter(|ch| ch.is_alphabetic()) {
        match script(ch) {
            Script::Hangul => hangul += 1,
            Script::Latin => latin += 1,
            Script::Other => other += 1,
        }
    }
    let letters = hangul + latin + other;
    if letters == 0 {
        return TitleScript::None;
    }
    let (best, count) = [
        (Script::Hangul, hangul),
        (Script::Latin, latin),
        (Script::Other, other),
    ]
    .into_iter()
    .max_by_key(|(_, count)| *count)
    .unwrap();
    if count * 2 > letters {
        TitleScript::One(best)
    } else {
        TitleScript::Mixed
    }
}

/// A sentence is kept when it is one non-empty line and more than half of its letters are the title's script. A
/// sentence with no letters is refused. The check guards only the model's reply.
fn fits(title: &str, sentence: &str) -> bool {
    let sentence = sentence.trim();
    if sentence
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        != 1
    {
        return false;
    }
    match title_script(title) {
        TitleScript::None => true,
        TitleScript::Mixed => false,
        TitleScript::One(wanted) => {
            let mut letters = 0;
            let mut of = 0;
            for ch in sentence.chars().filter(|ch| ch.is_alphabetic()) {
                letters += 1;
                if script(ch) == wanted {
                    of += 1;
                }
            }
            of * 2 > letters
        }
    }
}
