//! The goal driver's rules (build 3 design on lina#1306). [`pass`] reads the rows and applies an ordered rule table to
//! each goal that is open or stopped; every action is guarded by state, so running it again changes nothing, and no
//! rule calls the model. It admits the goal session's turns, which the caller runs. The sentence of a to-do from the
//! stuck rule or the limits rule is not a turn: [`phrase`] makes one request after that to-do has committed. Nor is the
//! sentence of a core event's notice: [`owed`] claims the notices owed one, and [`tell`] makes one request for each.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use tokio_postgres::Row;

use crate::briefing::Briefing;
use crate::events;
use crate::goal::{self, Goal};
use crate::goal_end;
use crate::model::{self, Model};
use crate::point;
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Turn};
use crate::verify;
use crate::work::{self, GoalId, NewRun, NewTodo, OpenedBy, Reading, StartedBy, TaskId, TodoId};

/// The goals a pass drives, oldest first.
const GOALS: &str = "SELECT goal_id, agent, conversation_id, title, state FROM work.goals
    WHERE state IN ('open', 'stopped')
    ORDER BY created_at, goal_id";

/// The goal's current state, wake count and title, re-read inside the agent's locked transaction.
const GOAL_STATE: &str = "SELECT state, wakes, title FROM work.goals WHERE goal_id = $1";

/// A turn of the goal's conversation that has not ended.
pub(crate) const PENDING: &str = "SELECT EXISTS (SELECT FROM memory.turns
    WHERE conversation_id = $1 AND state IN ('queued', 'running'))";

/// Runs count as the digest counts them: the ones that moved since the goal last opened.
const RUNS: &str = "SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
    WHERE g.goal_id = $1 AND r.state_at >= g.state_at";

const LIVE: &str = "SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('queued', 'running')";

/// Each planned task whose last run the core rejected for another cause than a lost machine, while the core's
/// rejections since the last run the plan or the goal's agent started are within `$2` and the task's attempts below
/// `$3`. As in [`READY`], no open to-do names it: the follow-up waits for the person's answer, which its brief carries.
/// The last run's brief is read with the task's: a revision the session sent lives only on that run.
const FOLLOW_UPS: &str = "SELECT t.task_id, t.brief, t.tool, r.cause, r.result, r.brief
    FROM work.tasks t
    JOIN LATERAL (SELECT * FROM work.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r ON true
    WHERE t.goal_id = $1 AND t.state = 'planned'
      AND r.state = 'rejected' AND r.verified_by = 'core' AND r.cause <> 'lost'
      AND (SELECT count(*) FROM work.runs f
           WHERE f.task_id = t.task_id AND f.state = 'rejected' AND f.verified_by = 'core' AND f.cause <> 'lost'
             AND f.attempt >= (SELECT coalesce(max(o.attempt), 0) FROM work.runs o
                               WHERE o.task_id = t.task_id AND o.started_by <> 'rule')) <= $2
      AND (SELECT count(*) FROM work.runs a WHERE a.task_id = t.task_id AND a.cause <> 'lost') < $3
      AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
    ORDER BY t.n";

/// The tasks ready to start, in plan order. Mirrors `ready` of the view work.goal_stand: planned, no doer, never had
/// a run, every task in its `after` list done, and no open to-do names it.
const READY: &str = "SELECT t.task_id, t.brief, t.tool FROM work.tasks t
    WHERE t.goal_id = $1 AND t.state = 'planned' AND t.doer IS NULL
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

/// The person's answers on a task: its to-dos that are done with an answer.
const ANSWERS: &str = "SELECT '- ' || what || ' -> ' || answer FROM work.todos
    WHERE task_id = $1 AND state = 'done' AND answer IS NOT NULL
    ORDER BY created_at, todo_id";

/// The skills the task names, written into the run's brief.
const SKILLS: &str = "SELECT skills FROM work.tasks WHERE task_id = $1";

const SAID: &str = "the person said something about this goal";

const ANSWER: &str = "a to-do of this goal, which is stopped, was answered";

const ANSWERED_OPEN: &str = "a to-do of this goal was answered";

const ZONE: &str = "SELECT timezone FROM memory.agents WHERE agent_id = $1";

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

/// What [`brief`] appends, in that order. A follow-up recovers a revised base as the run's brief before the first.
const BRIEF_ANSWERS: &str = "\n\nThe person's answers:\n";
const BRIEF_SKILLS: &str = "\n\nSkills: ";
const BRIEF_REJECTED: &str = "\n\nThe last run was rejected: ";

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
        brief += &format!("{BRIEF_ANSWERS}{}", answers.join("\n"));
    }
    let skills: Vec<String> = transaction.query_one(SKILLS, &[&task.0]).await?.get(0);
    if !skills.is_empty() {
        brief += &format!("{BRIEF_SKILLS}{}", skills.join(", "));
    }
    if let Some(rejected) = rejected {
        brief += &format!("{BRIEF_REJECTED}{}", rejected.cause);
        if let Some(result) = rejected.result {
            brief += &format!("\n\nIts result:\n{result}");
        }
    }
    Ok(brief)
}

/// The base a follow-up keeps. A rejected run that still starts with the task's brief, with only what [`brief`] added
/// after it, keeps that brief. A run the session revised keeps the text of its brief before those additions.
fn follow_base<'a>(task_brief: &'a str, run_brief: &'a str) -> &'a str {
    if let Some(rest) = run_brief.strip_prefix(task_brief)
        && (rest.is_empty()
            || rest.starts_with(BRIEF_ANSWERS)
            || rest.starts_with(BRIEF_SKILLS)
            || rest.starts_with(BRIEF_REJECTED))
    {
        return task_brief;
    }
    [BRIEF_ANSWERS, BRIEF_SKILLS, BRIEF_REJECTED]
        .into_iter()
        .filter_map(|marker| run_brief.find(marker))
        .min()
        .map(|at| &run_brief[..at])
        .unwrap_or(run_brief)
}

/// The goal's runs on their way, queued or running, which [`LIMITS`] `live` caps.
pub(crate) async fn live(transaction: &Transaction<'_>, goal: GoalId) -> Result<i64, StoreError> {
    Ok(transaction.query_one(LIVE, &[&goal.0]).await?.get(0))
}

/// The person's time zone: their LINA agent's, or UTC when none is named. The agent's row is under row-level security,
/// so it is read in that agent's scope.
pub(crate) async fn person_zone(store: &Store) -> Result<String, StoreError> {
    let person = store
        .shared(async |transaction| work::person(transaction).await)
        .await?;
    let Some(lina) = person.lina_agent.map(AgentId::new) else {
        return Ok("UTC".to_owned());
    };
    store
        .scoped(&lina, async |transaction| {
            let row = transaction.query_opt(ZONE, &[&lina.as_str()]).await?;
            Ok(row.map_or_else(|| "UTC".to_owned(), |row| row.get(0)))
        })
        .await
}

/// Shows the person the held to-dos whose goal has no other work (work::todos_idle), outside the day's count, then
/// those due at `at` (work::todos_due). An error in one is reported and the next one goes on.
pub async fn show_held(store: &Store, at: DateTime<Utc>) {
    // The idle ones go first, so none of them takes a place under the ceiling.
    let idle = store
        .shared(async |transaction| work::todos_idle(transaction).await)
        .await;
    match idle {
        Ok(idle) => {
            for (todo, keeper) in idle {
                show(store, &keeper, todo, None).await;
            }
        }
        Err(error) => store::report(&error),
    }
    let due = async {
        let zone = person_zone(store).await?;
        let due = store
            .shared(async |transaction| work::todos_due(transaction, at, &zone).await)
            .await?;
        Ok::<_, StoreError>((zone, due))
    };
    let (zone, due) = match due.await {
        Ok(due) => due,
        Err(error) => return store::report(&error),
    };
    for (todo, keeper) in due {
        show(store, &keeper, todo, Some((at, &zone))).await;
    }
}

/// Shows one held to-do, with its card in its keeper's chat in the same commit; a to-do of an agent the core does not
/// serve is shown with no card. With `set` it is shown as one due at that instant and zone, else at once. An error is
/// reported.
async fn show(store: &Store, keeper: &AgentId, todo: TodoId, set: Option<(DateTime<Utc>, &str)>) {
    let shown = store
        .scoped(keeper, async |transaction| {
            let row = talk::agent(transaction, keeper).await?;
            let shown = match set {
                Some((at, zone)) => work::todo_show(transaction, todo, at, zone).await?,
                None => work::todo_release(transaction, todo).await?,
            };
            if shown && let Some(row) = row {
                let chat = talk::app_conversation(transaction, keeper, &row).await?;
                point::card(transaction, chat, todo.0).await?;
            }
            Ok(())
        })
        .await;
    if let Err(error) = shown {
        store::report(&error);
    }
}

/// One pass: the checking runs are checked (rule 1), the held to-dos that are idle or due are shown ([`show_held`]),
/// then each goal that is open or stopped gets the rules in one transaction of its agent; then each goal that ended
/// gets its keeper's turn (crate::goal_end). Returns the turns it admitted, for the caller to run in their
/// conversations' queues, and the sentences to ask for after those transactions commit. An error in one goal is
/// reported and the pass moves on.
pub async fn pass(store: &Store) -> (Vec<Turn>, Vec<Say>) {
    verify::drive(store).await;
    let now = SystemTime::now().into();
    show_held(store, now).await;
    crate::channel_notice::channel_notices(store, now).await;
    let goals = store
        .shared(async |transaction| {
            Ok(transaction
                .query(GOALS, &[])
                .await?
                .iter()
                .map(|row| Goal {
                    id: GoalId(row.get(0)),
                    agent: AgentId::new(row.get::<_, String>(1)),
                    conversation: row.get(2),
                    title: row.get(3),
                    state: row.get(4),
                })
                .collect::<Vec<_>>())
        })
        .await;
    let goals = match goals {
        Ok(goals) => goals,
        Err(error) => {
            store::report(&error);
            return (Vec::new(), Vec::new());
        }
    };
    let mut turns = Vec::new();
    let mut says = Vec::new();
    for goal in &goals {
        let driven = store
            .scoped(&goal.agent, async |transaction| {
                drive(transaction, goal).await
            })
            .await;
        match driven {
            Ok(driven) => {
                turns.extend(driven.turn);
                says.extend(driven.say);
            }
            Err(error) => store::report(&error),
        }
    }
    turns.extend(goal_end::admit(store).await);
    (turns, says)
}

/// The rules 2 to 7 of one goal, in order, in its agent's transaction; a goal whose agent the core does not serve is
/// left alone.
async fn drive(transaction: &Transaction<'_>, goal: &Goal) -> Result<Driven, StoreError> {
    // Every work change takes this lock first, so none commits between the rules' reads: a run the core rejects after
    // the follow-up rule read it would otherwise leave the goal's agent the move, and wake a session for nothing.
    transaction.execute(events::LOCK, &[]).await?;
    let Some(row) = talk::agent(transaction, &goal.agent).await? else {
        return Ok(Driven::none());
    };
    let Some(goal_row) = transaction.query_opt(GOAL_STATE, &[&goal.id.0]).await? else {
        return Ok(Driven::none());
    };
    let (state, wakes): (String, i32) = (goal_row.get(0), goal_row.get(1));
    if !matches!(state.as_str(), "open" | "stopped") {
        return Ok(Driven::none());
    }
    let goal = &Goal {
        id: goal.id,
        agent: goal.agent.clone(),
        conversation: goal.conversation,
        title: goal_row.get(2),
        state,
    };
    let pending: bool = transaction
        .query_one(PENDING, &[&goal.conversation])
        .await?
        .get(0);
    let answered = if pending {
        false
    } else {
        transaction
            .query_one(ANSWERED, &[&goal.id.0, &goal.conversation])
            .await?
            .get(0)
    };
    if !pending && goal::untold(transaction, goal).await? {
        return Ok(Driven::turn(
            goal::admit_wake(transaction, goal, &row, SAID).await?,
        ));
    }
    if answered {
        let why = if goal.state == "open" {
            ANSWERED_OPEN
        } else {
            ANSWER
        };
        return Ok(Driven::turn(
            goal::admit_wake(transaction, goal, &row, why).await?,
        ));
    }
    if goal.state != "open" {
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
        let base = follow_base(follow_up.get(1), follow_up.get(5));
        if queue(
            transaction,
            &follow_up,
            base,
            StartedBy::Rule,
            Some(rejected),
        )
        .await?
        {
            live += 1;
        }
    }
    for ready in transaction.query(READY, &[&goal.id.0]).await? {
        if live >= LIMITS.live {
            break;
        }
        if queue(transaction, &ready, ready.get(1), StartedBy::Plan, None).await? {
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

/// Queues the next run of the task in `task` (its id and tool) from `base`; false when the record refused it.
async fn queue(
    transaction: &Transaction<'_>,
    task: &Row,
    base: &str,
    started_by: StartedBy,
    rejected: Option<Rejected<'_>>,
) -> Result<bool, StoreError> {
    let id = TaskId(task.get(0));
    let brief = brief(transaction, id, base, rejected).await?;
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
        once_key: Some(asked.key),
        options: asked.options,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let Some(todo) = work::todo_open(transaction, &goal.agent, new).await? else {
        return Ok(None);
    };
    let chat = talk::app_conversation(transaction, &goal.agent, row).await?;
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

/// The system prompt of an agent from its row's name, specialty and persona (crate::prompt).
type Prompt = fn(&str, &str, &str, &str, &Briefing) -> String;

const TODO_SENTENCE: &str = "Write one sentence for the person about this goal, in the language of the goal's title. \
                             Reply with that sentence alone.";

const NOTICE_SENTENCE: &str = "Write one sentence for the person about what the data says happened, in the language \
                               of the goal's title, or of the person's last words when there is no goal. Reply with \
                               that sentence alone.";

/// The owed notices' agents. The claim runs in each agent's own transaction, the only one that sees its turns and
/// messages.
const OWED: &str = "SELECT DISTINCT agent FROM work.notices WHERE sentence IS NULL ORDER BY agent";

/// One request, with no tools, for one sentence for the person. `prompt` is the agent's voice. None is the core's own
/// instruction and nothing of the agent's prompt, which is how a tool notice is asked.
struct Sentence<'a> {
    agent: &'a AgentId,
    /// What the sentence is for and its id: the log names both, and the id is the request's conversation.
    what: &'static str,
    id: uuid::Uuid,
    prompt: Option<Prompt>,
    instruction: &'static str,
    /// The one message, data only.
    content: String,
    /// The text whose language the sentence must be in.
    reference: &'a str,
}

impl Sentence<'_> {
    /// The reply, kept only when it is one line and one sentence and [`crate::voice::checks::keeps`] says it is in
    /// the reference's language, the same reading as a reply's language check. None for an agent the core does not
    /// serve, a failed request or any other reply.
    async fn ask(self, services: &Services) -> Option<String> {
        let loaded = services
            .store
            .scoped(self.agent, async |transaction| {
                talk::agent(transaction, self.agent).await
            })
            .await;
        let row = match loaded {
            Ok(row) => row?,
            Err(error) => {
                store::report(&error);
                return None;
            }
        };
        let model: String = row.get("model");
        let effort: String = row.get("reasoning_effort");
        let system = match self.prompt {
            Some(prompt) => {
                let display_name: String = row.get("display_name");
                let specialty: String = row.get("specialty");
                let persona: String = row.get("persona");
                format!(
                    "{}\n\n{}",
                    prompt(
                        self.agent.as_str(),
                        &display_name,
                        &specialty,
                        &persona,
                        &Briefing::default()
                    ),
                    self.instruction
                )
            }
            None => self.instruction.to_owned(),
        };
        let messages = [model::Message::User {
            content: self.content,
            parts: Vec::new(),
        }];
        let conversation = self.id.to_string();
        let request = model::Request {
            purpose: model::Purpose::Sentence { agent: self.agent },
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
        let text = match completion {
            Ok(completion) => completion.text,
            Err(error) => {
                eprintln!(
                    "lina-core: {} {} keeps no sentence: {}",
                    self.what,
                    self.id,
                    error.into_message()
                );
                return None;
            }
        };
        let sentence = text.trim();
        (crate::voice::checks::sole_sentence(sentence)
            && crate::voice::checks::keeps(self.reference, sentence))
        .then(|| sentence.to_owned())
    }
}

/// One request, in the goal's agent's voice, for the sentence of a to-do [`pass`] just opened, in the language of the
/// goal's title. Anything but a kept sentence leaves the line empty. The caller does not ask again: the to-do's key is
/// already held.
pub(crate) async fn phrase(services: &Services, say: Say) {
    let asked = Sentence {
        agent: &say.agent,
        what: "to-do",
        id: say.todo.0,
        prompt: Some(crate::prompt::goal_system),
        instruction: TODO_SENTENCE,
        content: format!(
            "goal: {}\nstate: {}\ncause: {}\nrecommend: {}",
            say.title, say.state, say.cause, say.recommend
        ),
        reference: &say.title,
    };
    let Some(sentence) = asked.ask(services).await else {
        return;
    };
    if let Err(error) = services
        .store
        .scoped(&say.agent, async |transaction| {
            work::todo_line(transaction, say.todo, &sentence).await
        })
        .await
    {
        store::report(&error);
    }
}

/// Claims every owed notice, agent by agent; each is asked for once. An error in one agent's claim is reported and the
/// others go on.
pub(crate) async fn owed(store: &Store) -> Vec<work::NoticeOwed> {
    let agents = store
        .shared(async |transaction| {
            Ok(transaction
                .query(OWED, &[])
                .await?
                .iter()
                .map(|row| AgentId::new(row.get::<_, String>(0)))
                .collect::<Vec<_>>())
        })
        .await;
    let agents = match agents {
        Ok(agents) => agents,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };
    let mut owed = Vec::new();
    for agent in &agents {
        match store
            .scoped(agent, async |transaction| {
                work::notices_owed(transaction, agent).await
            })
            .await
        {
            Ok(claimed) => owed.extend(claimed),
            Err(error) => store::report(&error),
        }
    }
    owed
}

/// One request for the sentence of a core event's notice [`owed`] claimed. A tool or channel notice is asked with the
/// core's own prompt and only what the person can use. Any other notice is asked in the agent's voice, its message the
/// reference, the kind and the data. Anything but a kept sentence leaves the stored sentence empty. The read of a
/// tool or channel notice then builds one.
pub(crate) async fn tell(services: &Services, owed: work::NoticeOwed) {
    let (label, reference) = match &owed.reference {
        work::Reference::Title(title) => ("goal", title.as_str()),
        work::Reference::Words(words) => ("the person's last words", words.as_str()),
    };
    let (content, instruction, prompt) = if let Some(speech) = crate::speech::speech(&owed.kind) {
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
    let Some(sentence) = asked.ask(services).await else {
        return;
    };
    if let Err(error) = services
        .store
        .scoped(&owed.agent, async |transaction| {
            work::notice_say(transaction, owed.notice, &sentence).await
        })
        .await
    {
        store::report(&error);
    }
}
