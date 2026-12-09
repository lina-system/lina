//! Reads of the record's views. They write nothing and take no lock.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{GoalId, TodoId};
use crate::run_result::RunResult;
use crate::store::{AgentId, StoreError, Transaction};

const STAND: &str = "SELECT reading, detail, since FROM work.goal_stand WHERE goal_id = $1";

/// A queued run a machine would take, when none joined can. `r` is the run and `t` its task. The item read and the
/// goal digest share this, so the card and the session name the same wait. Whether a joined machine can take the run
/// is [`super::run::machine_can_take`].
pub(crate) fn no_machine() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit =
            super::run::machine_can_take("able.tools", "able.facts", "r.tool", "t.needs->'joined'");
        format!(
            "r.state = 'queued'
            AND coalesce(r.tool, t.tool) IS DISTINCT FROM 'subagent'
            AND NOT EXISTS (
                SELECT 1 FROM work.machines able
                WHERE able.removed_at IS NULL
                  AND able.token_sha256 IS NOT NULL
                  AND coalesce((able.facts->>'slots')::int, 0) > (
                      SELECT count(*) FROM work.runs taken
                      WHERE taken.machine_id = able.machine_id
                        AND taken.state = 'running')
                  AND {fit}
                  AND (r.pin IS NULL OR r.pin = able.machine_id
                       OR r.state_at < now() - interval '5 minutes'))"
        )
    });
    SQL.as_str()
}

/// One item of `work.items` in the contract's `Item` shape, built whole by the SELECT, so the contract has one model. A
/// goal counts its tasks done of those not dropped, so a proven task moves the goal's item and writes no message.
/// `$hold` is the parameter that holds the seconds a machine is silent before its run reads as silent.
macro_rules! item_select {
    ($hold:literal) => {
        concat!(
            "SELECT json_build_object(
            'id', i.item_id, 'kind', i.kind, 'title', i.title, 'state', i.state, 'detail', i.detail,
            'since', floor(extract(epoch FROM i.since))::bigint, 'line', i.line, 'agent', i.agent,
            'doer', i.doer, 'on_person', i.on_person, 'goal_id', i.goal_id, 'task_id', i.task_id,
            'conversation_id', i.conversation_id, 'due', i.due,
            i.kind, CASE i.kind
                WHEN 'goal' THEN (SELECT json_build_object(
                        'purpose', g.purpose,
                        'area', g.area,
                        'direction', g.direction,
                        'decided', ARRAY(SELECT d.sentence FROM work.decisions d
                            WHERE d.goal_id = g.goal_id AND d.sentence IS NOT NULL ORDER BY d.decision_id),
                        'decisions', coalesce((SELECT json_agg(json_build_object(
                                    'sentence', d.sentence, 'data', d.data, 'origin', d.origin, 'tier', d.tier)
                                ORDER BY d.decision_id)
                            FROM work.decisions d WHERE d.goal_id = g.goal_id), '[]'),
                        'tasks_verified', CASE WHEN n.planned = 0 THEN NULL ELSE n.verified END,
                        'tasks_planned', CASE WHEN n.planned = 0 THEN NULL ELSE n.planned END,
                        'waits', i.waits)
                    FROM work.goals g
                    CROSS JOIN LATERAL (SELECT count(*) FILTER (WHERE state = 'done') AS verified,
                            count(*) FILTER (WHERE state <> 'dropped') AS planned
                        FROM work.tasks WHERE goal_id = g.goal_id) n
                    WHERE g.goal_id = i.item_id)
                WHEN 'task' THEN (SELECT json_build_object('n', t.n, 'purpose', t.purpose, 'done_when', t.done_when, 'after', t.after,
                    'runs', coalesce((SELECT json_agg(json_build_object(
                                'run', r.run_id, 'attempt', r.attempt, 'state', r.state,
                                'line', r.line,
                                'no_machine', NO_MACHINE_PREDICATE,
                                'result', r.result, 'machine', m.name,
                                'silent_since', CASE WHEN r.state = 'running' AND r.machine_id IS NOT NULL
                                        AND r.lease_until < now() - make_interval(secs => ",
            $hold,
            ")
                                    THEN floor(extract(epoch FROM m.seen_at))::bigint END,
                                'at', floor(extract(epoch FROM r.state_at))::bigint,
                                'pull_request', r.pull_request,
                                'artifacts', ARRAY(SELECT a.name FROM work.artifacts a
                                                   WHERE a.run_id = r.run_id ORDER BY a.name))
                            ORDER BY r.attempt)
                        FROM work.runs r LEFT JOIN work.machines m USING (machine_id)
                        WHERE r.task_id = t.task_id), '[]'))
                    FROM work.tasks t WHERE t.task_id = i.item_id)
                ELSE (SELECT (jsonb_build_object('options', w.options, 'reason', w.why,
                          'material', w.material, 'answer', w.answer, 'note', w.note,
                          'answered_by', w.ended_by, 'answer_source', w.answer_source, 'opened_by', w.opened_by,
                          'judgement', w.judgement, 'endable',
                          (w.opened_by = 'person'
                           OR (cardinality(w.options) = 0 AND NOT w.judgement
                               AND NOT starts_with(coalesce(w.once_key, ''), 'question:')
                               AND (w.goal_id IS NULL OR g.state IN ('done', 'stopped')))))
                          || CASE WHEN w.recommend <> '' THEN jsonb_build_object('recommend', w.recommend)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.once_key ~ '^decision:[1-9][0-9]*$'
                                  THEN jsonb_build_object('decision', substr(w.once_key, 10)::bigint)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.approval IS NOT NULL THEN jsonb_build_object('approval', w.approval)
                                  ELSE '{}'::jsonb END)::json
                      FROM work.todos w
                      LEFT JOIN work.goals g ON g.goal_id = w.goal_id
                      WHERE w.todo_id = i.item_id)
            END)
        FROM work.items i"
        )
    };
}

/// The filters every list shares: $1 on the person, $2 the agent that holds it, $3 the conversation.
macro_rules! item_filter {
    () => {
        " WHERE ($1::boolean = false OR i.on_person)
            AND ($2::text IS NULL OR (NOT i.on_person AND coalesce(i.doer, i.agent) = $2::text))
            AND ($3::uuid IS NULL OR i.conversation_id = $3::uuid)"
    };
}

/// The person's items first by keeper, then each agent's; earliest due, oldest, and a goal's tasks in plan order.
/// `item_id` only makes the order total. A conversation shows every state, else only what is still open.
fn with_no_machine(sql: &str) -> String {
    sql.replace("NO_MACHINE_PREDICATE", no_machine())
}

static ITEMS: LazyLock<String> = LazyLock::new(|| {
    with_no_machine(concat!(
        item_select!("$4"),
        item_filter!(),
        " AND ($3::uuid IS NOT NULL OR i.state NOT IN ('done', 'dropped'))
    ORDER BY NOT i.on_person, coalesce(i.doer, i.agent), i.due NULLS LAST, i.born, i.n, i.item_id"
    ))
});

static FINISHED: LazyLock<String> = LazyLock::new(|| {
    with_no_machine(concat!(
        item_select!("$5"),
        item_filter!(),
        " AND i.state IN ('done', 'dropped') ORDER BY i.since DESC, i.item_id LIMIT $4"
    ))
});

static ITEM: LazyLock<String> =
    LazyLock::new(|| with_no_machine(concat!(item_select!("$2"), " WHERE i.item_id = $1")));

const AGENT_SERVED: &str =
    "SELECT EXISTS (SELECT FROM work.agents WHERE id = $1 AND model IS NOT NULL)";

/// A machine not removed, with its runs now and the runners its own runner reports, passing ones named by `tools` and
/// failing ones by `failing`, each in the contract's `{name, state, failure, signIn, signingIn}`: why it fails,
/// whether a sign-in ask for it is open, and the state the newest ended one ended with. A `tools` that is not an object
/// is no list of runners.
const MACHINES: &str = "SELECT m.name, m.keeper, m.token_sha256 IS NOT NULL,
        floor(extract(epoch FROM m.seen_at))::bigint,
        coalesce((m.facts->>'slots')::int, 0),
        (SELECT count(*) FROM work.runs r WHERE r.machine_id = m.machine_id AND r.state = 'running'),
        CASE WHEN jsonb_typeof(m.tools) = 'object' THEN (
            SELECT coalesce(json_agg(json_build_object(
                'name', k,
                'state', CASE WHEN m.failing ? k THEN 'failing' ELSE 'passing' END,
                'failure', CASE WHEN m.failing ? k THEN json_build_object(
                    'kind', m.failing->k->'kind', 'exitCode', m.failing->k->'exit_code',
                    'tail', m.failing->k->'tail', 'since', m.failing->k->'since') END,
                'signIn', (SELECT a.state FROM work.machine_asks a
                           WHERE a.machine_id = m.machine_id AND a.action = 'sign-in' AND a.target = k
                             AND a.ended_at IS NOT NULL
                           ORDER BY a.ended_at DESC LIMIT 1),
                'signingIn', EXISTS (SELECT 1 FROM work.machine_asks a
                                     WHERE a.machine_id = m.machine_id AND a.action = 'sign-in' AND a.target = k
                                       AND a.ended_at IS NULL))
                ORDER BY k), '[]')
            FROM (SELECT jsonb_object_keys(m.tools) UNION SELECT jsonb_object_keys(m.failing)) AS named(k))
        ELSE '[]' END,
        m.facts->>'os',
        m.facts->>'arch',
        (m.facts->>'cpus')::int,
        (m.facts->>'memory')::bigint,
        (m.facts->>'steady')::boolean,
        (m.facts->>'fast_link')::boolean,
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'unconfined') = 'array' THEN m.facts->'unconfined' ELSE '[]' END)),
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'user_setup') = 'array' THEN m.facts->'user_setup' ELSE '[]' END)),
        (SELECT coalesce(json_agg(json_build_object(
                'index', g->'index', 'memory', g->'memory',
                'busy', EXISTS (SELECT 1 FROM work.runs r
                                WHERE r.machine_id = m.machine_id AND r.state = 'running'
                                  AND r.gpu = (g->>'index')::bigint))
                ORDER BY (g->>'index')::bigint), '[]')
            FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(m.facts->'gpus') = 'array' THEN m.facts->'gpus' ELSE '[]' END) AS g)
    FROM work.machines m WHERE m.removed_at IS NULL ORDER BY m.name";

const AGENTS: &str = "SELECT id, name, specialty, last_message_at, model, reasoning_effort, color
    FROM work.agents ORDER BY id";

const PERSON: &str = "SELECT lina_agent, watch_agent, name FROM work.person";

/// The to-dos the core raised (a once_key), and those an agent opened with no goal; the person's own tells nobody.
const TOLD: &str = "SELECT keeper, what, once_key, coalesce(answer, ''), approval FROM work.todos
    WHERE todo_id = $1 AND (once_key IS NOT NULL OR (goal_id IS NULL AND opened_by = 'agent'))";

const KEEPER: &str = "SELECT keeper FROM work.todos WHERE todo_id = $1";

const OPEN_RAISED: &str = "SELECT todo_id FROM work.todos
    WHERE state = 'open' AND starts_with(once_key, $1) ORDER BY created_at, todo_id";

/// One item of the work view, in the contract's `Item` shape.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Item(serde_json::Value);

impl Item {
    /// Whether the person can end this to-do with nothing said. False on a goal or a task.
    fn endable(&self) -> bool {
        self.0
            .pointer("/todo/endable")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    fn read(mut row: serde_json::Value) -> Self {
        let runs = row
            .pointer_mut("/task/runs")
            .and_then(serde_json::Value::as_array_mut);
        for run in runs.into_iter().flatten() {
            let kept = run
                .get("line")
                .and_then(serde_json::Value::as_str)
                .filter(|line| !line.is_empty())
                .map(str::to_owned);
            let result = run.as_object_mut().and_then(|run| run.remove("result"));
            let stands = result
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .and_then(RunResult::parse)
                .map(|result| result.stands);
            run["line"] = kept.or(stands).into();
        }
        Self(row)
    }
}

/// What a list of items holds; the filters are joined with AND.
#[derive(Clone, Copy, Debug, Default)]
pub struct Filter<'a> {
    pub on_person: bool,
    pub agent: Option<&'a AgentId>,
    pub conversation: Option<Uuid>,
    /// Only the done and dropped items, newest first, this many at most.
    pub finished: Option<i64>,
    /// How long a run's machine is silent before the run reads as silent.
    pub hold: Duration,
}

/// One agent that is not deleted. One whose `model` is set is an agent the core serves.
#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub specialty: String,
    /// Unix epoch seconds. Absent when the person's conversation has no message yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<f64>,
    /// The model this agent runs on. Null when none is set.
    pub model: Option<String>,
    /// The reasoning effort this agent runs on. Null when no model is set.
    pub reasoning_effort: Option<String>,
    /// `#rrggbb`. Null when none is set.
    pub color: Option<String>,
}

#[derive(Debug, Default)]
pub struct Person {
    pub lina_agent: Option<String>,
    pub watch_agent: Option<String>,
    pub name: Option<String>,
}

/// One work machine of the record, in the contract's `Machine` shape.
#[derive(Debug, Serialize)]
pub struct Machine {
    pub name: String,
    pub keeper: String,
    /// It holds a token: its runner joined.
    pub joined: bool,
    #[serde(rename = "seenAt")]
    pub seen_at: Option<i64>,
    /// How many runs it has room for.
    pub cap: i32,
    /// Its runs in state running.
    pub running: i64,
    /// Its runners by name, each `{name, state, failure, signIn, signingIn}`, built by the SELECT.
    pub runners: serde_json::Value,
    /// From the last poll. Null when that key is absent, which is before the first poll.
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpus: Option<i32>,
    /// In MiB.
    pub memory: Option<i64>,
    pub steady: Option<bool>,
    #[serde(rename = "fastLink")]
    pub fast_link: Option<bool>,
    /// The tools it runs without their sandbox, from the last poll. Empty when none, and before the first poll.
    pub unconfined: Vec<String>,
    /// The tools that still read the machine user's own setup, from the last poll. Empty when none, and before the
    /// first poll.
    #[serde(rename = "userSetup")]
    pub user_setup: Vec<String>,
    /// Its offered GPUs from the last poll, each `{index, memory, busy}`, built by the SELECT; busy while a batch run
    /// holds it. Empty before the first poll.
    pub gpus: serde_json::Value,
}

/// A to-do raised with a once_key, or one an agent opened outside a goal: who keeps it, what it asks and its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub keeper: AgentId,
    pub what: String,
    /// None for the to-do an agent opened.
    pub once_key: Option<String>,
    /// The answer that ended it; empty while it is open.
    pub answer: String,
    /// What an approval's card showed: its target, code and data; None for any other to-do.
    pub approval: Option<Value>,
}

/// Where a goal stands, read from its rows (W6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// No task and no wake, while the open judgement to-dos are at the ceiling.
    NotStarted,
    /// The goal's agent has the move.
    Running,
    /// Something else has the move: a run, a check, a to-do.
    Waiting,
    Stopped,
    /// The agent has the move and three wakes in a row changed nothing.
    Stuck,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stand {
    pub reading: Reading,
    /// What the agent has to do, one line for each thing pending, why a goal has not started, or the reason it stopped.
    pub detail: Vec<String>,
    /// The goal's last change.
    pub since: SystemTime,
}

/// The goal's reading, or None when there is no such goal.
pub async fn stand(
    transaction: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<Stand>, StoreError> {
    let Some(row) = transaction.query_opt(STAND, &[&goal.0]).await? else {
        return Ok(None);
    };
    let reading = match row.get::<_, &str>(0) {
        "not_started" => Reading::NotStarted,
        "running" => Reading::Running,
        "waiting" => Reading::Waiting,
        "stopped" => Reading::Stopped,
        "stuck" => Reading::Stuck,
        "done" => Reading::Done,
        other => unreachable!("work.goal_stand has no reading {other}"),
    };
    Ok(Some(Stand {
        reading,
        detail: row.get(1),
        since: row.get(2),
    }))
}

/// The items the filter holds, in the one order of the list, or newest first for the finished ones.
pub async fn items(
    transaction: &Transaction<'_>,
    filter: &Filter<'_>,
) -> Result<Vec<Item>, StoreError> {
    let agent = filter.agent.map(AgentId::as_str);
    let hold = filter.hold.as_secs_f64();
    let rows = match filter.finished {
        Some(limit) => {
            transaction
                .query(
                    FINISHED.as_str(),
                    &[
                        &filter.on_person,
                        &agent,
                        &filter.conversation,
                        &limit,
                        &hold,
                    ],
                )
                .await?
        }
        None => {
            transaction
                .query(
                    ITEMS.as_str(),
                    &[&filter.on_person, &agent, &filter.conversation, &hold],
                )
                .await?
        }
    };
    Ok(rows.iter().map(|row| Item::read(row.get(0))).collect())
}

/// Whether the person can end this to-do with nothing said, the same `todo.endable` the item read gives.
pub(super) async fn todo_endable(
    transaction: &Transaction<'_>,
    todo: TodoId,
) -> Result<bool, StoreError> {
    Ok(item(transaction, todo.0, Duration::ZERO)
        .await?
        .is_some_and(|item| item.endable()))
}

/// The item, or None when no goal, task or to-do has that id.
pub async fn item(
    transaction: &Transaction<'_>,
    id: Uuid,
    hold: Duration,
) -> Result<Option<Item>, StoreError> {
    let row = transaction
        .query_opt(ITEM.as_str(), &[&id, &hold.as_secs_f64()])
        .await?;
    Ok(row.map(|row| Item::read(row.get(0))))
}

/// Whether the core serves this agent.
pub async fn agent_served(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(transaction
        .query_one(AGENT_SERVED, &[&agent.as_str()])
        .await?
        .get(0))
}

pub async fn person(transaction: &Transaction<'_>) -> Result<Person, StoreError> {
    let row = transaction.query_opt(PERSON, &[]).await?;
    Ok(row.map_or_else(Person::default, |row| Person {
        lina_agent: row.get(0),
        watch_agent: row.get(1),
        name: row.get(2),
    }))
}

/// Every agent that is not deleted, by id. An agent the core serves is one whose model is set.
pub async fn agents(transaction: &Transaction<'_>) -> Result<Vec<Agent>, StoreError> {
    let rows = transaction.query(AGENTS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| Agent {
            id: row.get(0),
            name: row.get(1),
            specialty: row.get(2),
            last_message_at: row.get(3),
            model: row.get(4),
            reasoning_effort: row.get(5),
            color: row.get(6),
        })
        .collect())
}

/// Every machine not removed, by name.
pub async fn machines(transaction: &Transaction<'_>) -> Result<Vec<Machine>, StoreError> {
    let rows = transaction.query(MACHINES, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| Machine {
            name: row.get(0),
            keeper: row.get(1),
            joined: row.get(2),
            seen_at: row.get(3),
            cap: row.get(4),
            running: row.get(5),
            runners: row.get(6),
            os: row.get(7),
            arch: row.get(8),
            cpus: row.get(9),
            memory: row.get(10),
            steady: row.get(11),
            fast_link: row.get(12),
            unconfined: row.get(13),
            user_setup: row.get(14),
            gpus: row.get(15),
        })
        .collect())
}

/// The to-do when the core raised it with a once_key or an agent opened it outside a goal; None for any other to-do or
/// no such to-do.
pub async fn todo_told(
    transaction: &Transaction<'_>,
    todo: TodoId,
) -> Result<Option<Told>, StoreError> {
    let row = transaction.query_opt(TOLD, &[&todo.0]).await?;
    Ok(row.map(|row| Told {
        keeper: AgentId::new(row.get::<_, String>(0)),
        what: row.get(1),
        once_key: row.get(2),
        answer: row.get(3),
        approval: row.get(4),
    }))
}

/// The agent that keeps the to-do; None when no to-do has the id.
pub async fn todo_keeper(
    transaction: &Transaction<'_>,
    todo: TodoId,
) -> Result<Option<AgentId>, StoreError> {
    let row = transaction.query_opt(KEEPER, &[&todo.0]).await?;
    Ok(row.map(|row| AgentId::new(row.get::<_, String>(0))))
}

/// The open to-dos whose once_key starts with `prefix`, oldest first.
pub async fn todos_raised(
    transaction: &Transaction<'_>,
    prefix: &str,
) -> Result<Vec<TodoId>, StoreError> {
    let rows = transaction.query(OPEN_RAISED, &[&prefix]).await?;
    Ok(rows.iter().map(|row| TodoId(row.get(0))).collect())
}
