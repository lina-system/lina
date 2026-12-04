//! The goal session (build 3 design on lina#1306): one goal, one conversation of kind `goal`. A turn there stands alone
//! on a digest rendered from the rows, and what the person said about the goal elsewhere reaches it once, through a
//! note, or again when the turn that carried it failed or was interrupted. A step of the person's own conversation gets
//! a note too, when the agent's goals changed since its last.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::drive::LIMITS;
use crate::prompt;
use crate::run_result::RunResult;
use crate::store::{AgentId, StoreError, Transaction};
use crate::turn::{self, Kind, Opener, Services, Turn};
use crate::work::{self, GoalId, TaskId};

const CONVERSATION: &str =
    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
    VALUES ($1, $2, 'goal', $3)";

const OF_CONVERSATION: &str =
    "SELECT goal_id, agent, title, state FROM work.goals WHERE conversation_id = $1";

const TASK: &str = "SELECT task_id FROM work.tasks WHERE goal_id = $1 AND n = $2";

/// The digest's read of the goal: its reading, its decisions in order, each with who made it, the open to-dos, and
/// the limits used. Runs count as the run limit counts them: the ones that moved since the goal last opened.
const RECORD: &str = "SELECT g.direction, s.reading, s.detail,
        ARRAY(SELECT d.sentence || ' (' || d.origin || coalesce(', tier ' || d.tier, '') || ')'
              FROM work.decisions d WHERE d.goal_id = g.goal_id ORDER BY d.decision_id),
        ARRAY(SELECT w.todo_id::text || ' ' || w.what || '. Why: ' || w.why || '. Recommended: ' || w.recommend
                     || '.' || coalesce(' (task ' || t.n || ')', '')
              FROM work.todos w LEFT JOIN work.tasks t ON t.task_id = w.task_id
              WHERE w.goal_id = g.goal_id AND w.state = 'open' ORDER BY w.created_at, w.todo_id),
        (SELECT count(*) FROM work.runs r JOIN work.tasks t USING (task_id)
         WHERE t.goal_id = g.goal_id AND r.state_at >= g.state_at),
        g.wakes
    FROM work.goals g JOIN work.goal_stand s USING (goal_id)
    WHERE g.goal_id = $1";

/// The digest's read of the tasks in plan order, each with its runs in order. The last column is the item read's
/// `no_machine`.
const TASKS: &str = concat!(
    "SELECT t.n, t.title, i.state, t.done_when, t.after,
        r.attempt, r.state, r.verified_by, r.cause, r.result, t.doer, t.line,
        CASE WHEN l.state = 'stopped' THEN l.state_why END,
        coalesce((",
    crate::work::no_machine!(),
    "), false)
    FROM work.tasks t JOIN work.items i ON i.item_id = t.task_id LEFT JOIN work.runs r ON r.task_id = t.task_id
        LEFT JOIN work.goals l ON l.task_id = t.task_id
    WHERE t.goal_id = $1
    ORDER BY t.n, r.attempt"
);

/// The person's words of agent `$1` pointed at the goal `$2` from another conversation than the goal's own, `$3`, that
/// its session may not have read: never told, or told by a turn of the goal's conversation that ended in one of the
/// `states`. `told` names that turn; ids compare as text, so a `told` that is no id names none.
macro_rules! undelivered {
    ($states:literal) => {
        concat!(
            "messages.agent_id = $1 AND messages.role = 'user' AND messages.speaker = 'owner'
          AND messages.native #>> '{ref,id}' = $2 AND messages.conversation_id <> $3
          AND (NOT (messages.native ? 'told') OR EXISTS (SELECT FROM memory.turns
              WHERE turns.conversation_id = $3::uuid AND turns.turn_id::text = messages.native ->> 'told'
                AND turns.state IN (",
            $states,
            ")))"
        )
    };
}

/// The person's undelivered words on the goal, oldest first, marked told by the turn `$4` that carries them. A turn
/// that holds them (queued, running or complete) keeps them from every other.
const SAID: &str = concat!(
    "WITH told AS (
        UPDATE memory.messages SET native = native || jsonb_build_object('told', $4::uuid)
        WHERE ",
    undelivered!("'failed', 'interrupted'"),
    "
        RETURNING message_id, content)
    SELECT content FROM told ORDER BY message_id"
);

/// Whether [`SAID`] would read a word the driver wakes the session for; it marks none. An interrupted turn's words
/// wait for the next turn, since the person's stop and a restart of the core both leave `interrupted`, and a stop must
/// not wake the goal again. Words a failed turn carried wake it only until its conversation's last `$4` turns all
/// failed or were interrupted.
const UNTOLD: &str = concat!(
    "SELECT EXISTS (SELECT FROM memory.messages WHERE ",
    undelivered!("'failed'"),
    "
          AND (NOT (messages.native ? 'told')
               OR (SELECT count(*) FROM (SELECT turns.state FROM memory.turns WHERE turns.conversation_id = $3::uuid
                                        ORDER BY turns.seq DESC LIMIT $4) AS last
                   WHERE last.state IN ('failed', 'interrupted')) < $4))"
);

/// The agent's goals as the work view shows them, or every agent's when it is the person's `lina_agent`, which watches
/// all goals (lina#1416). The work tables carry no agent scope (0039), so the agent's own transaction reads every
/// goal, and the views read no conversation. Detail is the stand's lines, which the agent is told.
const GOALS: &str =
    "SELECT i.item_id, i.title, i.state, s.detail, i.line, coalesce(a.name, i.agent), w.watches
    FROM work.items i
    JOIN work.goal_stand s ON s.goal_id = i.item_id
    LEFT JOIN work.agents a ON a.id = i.agent
    CROSS JOIN (SELECT EXISTS (SELECT FROM work.person WHERE lina_agent = $1) AS watches) w
    WHERE i.kind = 'goal' AND (w.watches OR i.agent = $1)
    ORDER BY i.born, i.item_id";

/// The readings of the watcher's account, in its order; a done goal is left out.
const READINGS: [&str; 4] = ["running", "waiting", "stuck", "stopped"];

/// The goal lines the conversation's last note carried.
const SEEN: &str = "SELECT native #> '{note,goals}' FROM memory.messages
    WHERE conversation_id = $1 AND native ? 'note'
    ORDER BY message_id DESC LIMIT 1";

/// The rows of the conversation a digest repeats.
const EARLIER: usize = 8;

const WORDS: &str = "the person wrote in this goal's conversation; their message follows.";

pub(crate) const UNSERVED: &str = "the core no longer serves this agent";

/// The goal whose conversation this is, with what the tools need of it.
pub struct Goal {
    pub id: GoalId,
    pub agent: AgentId,
    pub conversation: Uuid,
    pub title: String,
    pub state: String,
}

/// Opens a goal of `agent` with its conversation; the driver admits its first wake. Caller's transaction is scoped to
/// the agent. `row` is the agent row of turn::agent. `task` is the handed task a linked goal carries.
pub async fn open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    title: &str,
    direction: &str,
    task: Option<TaskId>,
) -> Result<GoalId, StoreError> {
    let system = prompt::goal_system(
        agent.as_str(),
        row.get("display_name"),
        row.get("specialty"),
        row.get("persona"),
    );
    let conversation = Uuid::new_v4();
    transaction
        .execute(CONVERSATION, &[&conversation, &agent.as_str(), &system])
        .await?;
    let goal = work::goal_open(transaction, agent, conversation, title, direction, None).await?;
    if let Some(task) = task {
        work::goal_link(transaction, goal, task).await?;
    }
    Ok(goal)
}

pub async fn of_conversation(
    transaction: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<Goal>, StoreError> {
    let row = transaction
        .query_opt(OF_CONVERSATION, &[&conversation])
        .await?;
    Ok(row.map(|row| Goal {
        id: GoalId(row.get(0)),
        agent: AgentId::new(row.get::<_, String>(1)),
        conversation,
        title: row.get(2),
        state: row.get(3),
    }))
}

/// The task numbered `n` in the goal.
pub(crate) async fn task(
    transaction: &Transaction<'_>,
    goal: GoalId,
    n: i32,
) -> Result<Option<TaskId>, StoreError> {
    let row = transaction.query_opt(TASK, &[&goal.0, &n]).await?;
    Ok(row.map(|row| TaskId(row.get(0))))
}

/// The agent's app conversation, where its cards go; None when the core no longer serves the agent.
pub(crate) async fn chat(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Option<Uuid>, StoreError> {
    let Some(row) = turn::agent(transaction, agent).await? else {
        return Ok(None);
    };
    Ok(Some(
        turn::app_conversation(transaction, agent, &row).await?,
    ))
}

/// Renders the digest of the goal's queued turn `turn` from the rows and marks the person's pointed words it carries as
/// told by that turn.
pub async fn digest(
    transaction: &Transaction<'_>,
    goal: &Goal,
    turn: Uuid,
) -> Result<String, StoreError> {
    let record = transaction.query_one(RECORD, &[&goal.id.0]).await?;
    let tasks = transaction.query(TASKS, &[&goal.id.0]).await?;
    let session = goal.conversation.to_string();
    let earlier = turn::entries(transaction, &goal.agent, Some(&session)).await?;
    let said = said(transaction, goal, turn).await?;
    let (direction, reading): (&str, &str) = (record.get(0), record.get(1));
    let mut lines = vec![
        format!("Goal: {}", goal.title),
        format!("Direction: {direction}"),
        format!("Stand: {reading}"),
    ];
    lines.extend(bullets(&record.get::<_, Vec<String>>(2)));
    section(
        &mut lines,
        "Decided:",
        bullets(&record.get::<_, Vec<String>>(3)),
    );
    section(&mut lines, "Tasks:", plan(&tasks));
    section(
        &mut lines,
        "Open to-dos:",
        bullets(&record.get::<_, Vec<String>>(4)),
    );
    let (runs, wakes): (i64, i32) = (record.get(5), record.get(6));
    lines.push(format!(
        "Limits used: {runs} of {} runs, {wakes} of {} wakes.",
        LIMITS.runs, LIMITS.wakes
    ));
    let earlier = earlier[earlier.len().saturating_sub(EARLIER)..]
        .iter()
        .map(|entry| match entry.role.as_str() {
            "user" => format!("- person: {}", words(&entry.content)),
            _ => format!("- you: {}", entry.content),
        })
        .collect();
    section(&mut lines, "Earlier in this conversation:", earlier);
    section(
        &mut lines,
        "The person said about this goal:",
        bullets(&said),
    );
    Ok(lines.join("\n"))
}

/// Admits a wake of the goal's session: a queued turn whose first message is the digest and `why`.
pub async fn admit_wake(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    why: &str,
) -> Result<Turn, StoreError> {
    let mut turn = turn::queue_turn(
        transaction,
        &goal.agent,
        row,
        goal.conversation,
        Uuid::new_v4(),
    )
    .await?;
    let digest = digest(transaction, goal, turn.id).await?;
    turn.content = turn::insert_message(
        transaction,
        &turn,
        &turn.message,
        row.get("timezone"),
        Opener::Goal,
        &format!("{digest}\n\nWhy you are woken: {why}"),
        &[],
        Some(by_core()),
    )
    .await?;
    Ok(turn)
}

/// Admits a turn the person opened in the goal's conversation: the digest row (speaker gateway), then the person's
/// message under the turn's opening uid with its item ref. Returns the Turn with the person's content.
pub async fn admit_words(
    transaction: &Transaction<'_>,
    goal: &Goal,
    row: &Row,
    id: Uuid,
    words: &str,
    images: &[String],
    item: Option<Uuid>,
) -> Result<Turn, StoreError> {
    let mut turn = turn::queue_turn(transaction, &goal.agent, row, goal.conversation, id).await?;
    let digest = digest(transaction, goal, turn.id).await?;
    let timezone = row.get("timezone");
    // The digest goes first, so the request reads it before the person's words.
    turn::insert_message(
        transaction,
        &turn,
        &turn::uid(&goal.agent),
        timezone,
        Opener::Goal,
        &format!("{digest}\n\nWhy you are woken: {WORDS}"),
        &[],
        Some(by_core()),
    )
    .await?;
    turn.content = turn::insert_message(
        transaction,
        &turn,
        &turn.message,
        timezone,
        Opener::Owner,
        words,
        images,
        turn::pointing(item),
    )
    .await?;
    Ok(turn)
}

/// The one appended note of a step: stores at most one `user` row (Opener::Note, native.note) in the running turn.
pub async fn note(
    services: &Services,
    turn: &Turn,
    kind: Kind,
    timezone: &str,
) -> Result<(), String> {
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            let note = match kind {
                Kind::Goal => heard(transaction, turn).await?,
                Kind::App => changed(transaction, turn).await?,
            };
            if let Some((words, native)) = note {
                turn::insert_message(
                    transaction,
                    turn,
                    &turn::uid(&turn.agent),
                    timezone,
                    Opener::Note,
                    &words,
                    &[],
                    Some(native),
                )
                .await?;
            }
            Ok(())
        })
        .await
        .map_err(turn::stored)
}

/// A goal turn's note: what the person said about the goal elsewhere since its session last read it.
async fn heard(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<(String, Value)>, StoreError> {
    let Some(goal) = of_conversation(transaction, turn.conversation).await? else {
        return Ok(None);
    };
    let said = said(transaction, &goal, turn.id).await?;
    if said.is_empty() {
        return Ok(None);
    }
    let words = format!(
        "The person said about this goal:\n{}",
        bullets(&said).join("\n")
    );
    Ok(Some((words, by_core())))
}

/// A conversation turn's note: the line of each goal of the agent that changed since the conversation's last note. A
/// done goal is told once, then left out. An agent with no goal never gets one. The watcher's note covers every
/// agent's goals, names each one's keeper, and ends with an account of the goals open now and the ones stuck.
async fn changed(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<(String, Value)>, StoreError> {
    let rows = transaction.query(GOALS, &[&turn.agent.as_str()]).await?;
    let Some(watches) = rows.first().map(|row| row.get::<_, bool>(6)) else {
        return Ok(None);
    };
    let goals: Vec<(String, String, bool)> = rows
        .iter()
        .map(|row| {
            let id: Uuid = row.get(0);
            (
                id.to_string(),
                live_line(row, id, watches),
                row.get::<_, &str>(2) == "done",
            )
        })
        .collect();
    let seen: HashMap<String, String> = transaction
        .query_opt(SEEN, &[&turn.conversation.to_string()])
        .await?
        .and_then(|row| row.get::<_, Option<Json<HashMap<String, String>>>>(0))
        .map_or_else(HashMap::new, |Json(seen)| seen);
    let changed: Vec<String> = goals
        .iter()
        .filter(|(id, line, done)| (!done || seen.contains_key(id)) && seen.get(id) != Some(line))
        .map(|(_, line, _)| line.clone())
        .collect();
    if changed.is_empty() {
        return Ok(None);
    }
    let live: Map<String, Value> = goals
        .into_iter()
        .filter(|(_, _, done)| !done)
        .map(|(id, line, _)| (id, Value::String(line)))
        .collect();
    let words = if watches {
        format!(
            "Goals of every agent changed since your last step:\n{}\n{}",
            bullets(&changed).join("\n"),
            account(&rows)
        )
    } else {
        format!(
            "Your goals changed since your last step:\n{}",
            bullets(&changed).join("\n")
        )
    };
    Ok(Some((words, json!({"note": {"goals": live}}))))
}

/// The watcher's account from every goal's row: how many open goals stand at each reading, then the stuck ones.
fn account(rows: &[Row]) -> String {
    let count = |reading: &str| {
        rows.iter()
            .filter(|row| row.get::<_, &str>(2) == reading)
            .count()
    };
    let counts: Vec<String> = READINGS
        .iter()
        .map(|reading| (count(reading), reading))
        .filter(|(n, _)| *n > 0)
        .map(|(n, reading)| format!("{n} {reading}"))
        .collect();
    let stuck: Vec<String> = rows
        .iter()
        .filter(|row| row.get::<_, &str>(2) == "stuck")
        .map(|row| {
            let (id, title, keeper): (Uuid, &str, &str) = (row.get(0), row.get(1), row.get(5));
            format!("{title} (goal {id}, kept by {keeper})")
        })
        .collect();
    let counts = if counts.is_empty() {
        "no goal open".to_owned()
    } else {
        counts.join(", ")
    };
    let stuck = if stuck.is_empty() {
        "none".to_owned()
    } else {
        stuck.join("; ")
    };
    format!("Now: {counts}. Stuck now: {stuck}.")
}

/// A goal's live line from its row of the work view: title, id, the keeper for the watcher, reading and detail, then the
/// agent's line.
fn live_line(row: &Row, id: Uuid, watches: bool) -> String {
    let (title, state, detail, line): (&str, &str, Vec<String>, &str) =
        (row.get(1), row.get(2), row.get(3), row.get(4));
    let mut live = if watches {
        format!(
            "{title} (goal {id}, kept by {}): {state}",
            row.get::<_, &str>(5)
        )
    } else {
        format!("{title} (goal {id}): {state}")
    };
    if !detail.is_empty() {
        live += &format!(" - {}", detail.join("; "));
    }
    if !line.is_empty() {
        live += &format!(". {line}");
    }
    live
}

/// Reads the person's undelivered words on the goal and marks them told by `turn`, the goal turn that carries them.
async fn said(
    transaction: &Transaction<'_>,
    goal: &Goal,
    turn: Uuid,
) -> Result<Vec<String>, StoreError> {
    let rows = transaction
        .query(
            SAID,
            &[
                &goal.agent.as_str(),
                &goal.id.0.to_string(),
                &goal.conversation.to_string(),
                &turn,
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| words(row.get(0)).to_owned())
        .collect())
}

/// Whether the person said something about the goal elsewhere that its session has not read, within [`LIMITS`] `tries`.
pub(crate) async fn untold(transaction: &Transaction<'_>, goal: &Goal) -> Result<bool, StoreError> {
    let row = transaction
        .query_one(
            UNTOLD,
            &[
                &goal.agent.as_str(),
                &goal.id.0.to_string(),
                &goal.conversation.to_string(),
                &LIMITS.tries,
            ],
        )
        .await?;
    Ok(row.get(0))
}

/// The text with every run of whitespace one space, for a line the person reads on one line.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The digest's task lines: each task with its state and done condition, then one line for each run. A verified run's
/// result is cut to one line; a live or unverified one's is given whole, since the session may verify it now. A queued
/// run no joined machine can take says so on its line, so the session does not treat that wait as work in progress.
fn plan(rows: &[Row]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut last = None;
    for row in rows {
        let n: i32 = row.get(0);
        if last != Some(n) {
            last = Some(n);
            let (title, state, done_when, after): (&str, &str, &str, Vec<i32>) =
                (row.get(1), row.get(2), row.get(3), row.get(4));
            let mut line = format!("{n}. {title} [{state}] done when: {done_when}");
            if let Some(doer) = row.get::<_, Option<&str>>(10) {
                line += &format!("; handed to {doer}");
                if let Some(why) = row.get::<_, Option<&str>>(12) {
                    line += &format!(", whose goal stopped: {}", one_line(why));
                }
                let ended: &str = row.get(11);
                if !ended.is_empty() {
                    line += &format!(": {ended}");
                }
            }
            if !after.is_empty() {
                let after: Vec<String> = after.iter().map(i32::to_string).collect();
                line += &format!("; after {}", after.join(", "));
            }
            lines.push(line);
        }
        let Some(attempt) = row.get::<_, Option<i32>>(5) else {
            continue;
        };
        let (state, verified_by, cause, result): (&str, Option<&str>, &str, Option<&str>) =
            (row.get(6), row.get(7), row.get(8), row.get(9));
        let no_machine: bool = row.get(13);
        let mut line = format!("   run {attempt}: {state}");
        if let Some(verified_by) = verified_by {
            line += &format!(" by {verified_by}");
        }
        if !cause.is_empty() {
            line += &format!(": {cause}");
        }
        if no_machine {
            line += "; no machine can take it";
        }
        let result = result.unwrap_or_default();
        if verified_by.is_some() {
            if let Some(gist) = gist(result) {
                line += &format!(". {gist}");
            }
            lines.push(line);
        } else {
            lines.push(line);
            lines.extend(result.lines().map(|text| format!("     {text}")));
        }
    }
    lines
}

/// A verified run's result in one line: what it says stands, else its first line with text.
fn gist(result: &str) -> Option<String> {
    RunResult::parse(result)
        .map(|run_result| run_result.stands)
        .filter(|stands| !stands.is_empty())
        .or_else(|| {
            result
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
        })
}

/// A heading and its lines; a section with no line is left out.
fn section(lines: &mut Vec<String>, heading: &str, items: Vec<String>) {
    if !items.is_empty() {
        lines.push(heading.to_owned());
        lines.extend(items);
    }
}

fn bullets(items: &[String]) -> Vec<String> {
    items.iter().map(|item| format!("- {item}")).collect()
}

/// A stored message of the person's without its first line and the blank line after it.
fn words(content: &str) -> &str {
    content
        .split_once("\n\n")
        .map_or(content, |(_, words)| words)
}

/// The native members of a row the core wrote into a turn, which the history does not show.
fn by_core() -> Value {
    json!({"note": {}})
}
