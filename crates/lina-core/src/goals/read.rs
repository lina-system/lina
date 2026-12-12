//! Read-only views of the goals record; take no lock and emit no event.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::{GoalId, TodoId, query_col, query_map, query_opt_col};
use crate::goals::run_result::RunResult;
use crate::permissions::words;
use crate::store::{AgentId, StoreError, Transaction};

const STAND: &str = "SELECT reading, detail, since FROM goals.goal_stand WHERE goal_id = $1";

/// Shared between the item read and goal digest so card and session agree on `no_node`.
pub(crate) fn no_node() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit =
            super::run::machine_can_take("able.tools", "able.facts", "r.tool", "t.needs->'joined'");
        format!(
            "r.state = 'queued'
            AND NOT EXISTS (
                SELECT 1 FROM public.nodes able
                WHERE able.removed_at IS NULL
                  AND able.token_sha256 IS NOT NULL
                  AND coalesce((able.facts->>'slots')::int, 0) > (
                      SELECT count(*) FROM goals.runs taken
                      WHERE taken.node_id = able.node_id AND taken.state = 'running')
                  AND {fit}
                  AND (r.pin IS NULL OR r.pin = able.node_id
                       OR r.state_at < now() - interval '5 minutes'))"
        )
    });
    SQL.as_str()
}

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
                        'purpose', g.purpose, 'area', g.area, 'direction', g.direction,
                        'decided', ARRAY(SELECT d.sentence FROM goals.decisions d
                            WHERE d.goal_id = g.goal_id AND d.sentence IS NOT NULL ORDER BY d.decision_id),
                        'decisions', coalesce((SELECT json_agg(json_build_object(
                                    'sentence', d.sentence, 'data', d.data, 'origin', d.origin, 'tier', d.tier)
                                ORDER BY d.decision_id)
                            FROM goals.decisions d WHERE d.goal_id = g.goal_id), '[]'),
                        'tasks_verified', CASE WHEN n.planned = 0 THEN NULL ELSE n.verified END,
                        'tasks_planned', CASE WHEN n.planned = 0 THEN NULL ELSE n.planned END,
                        'waits', i.waits)
                    FROM goals.goals g
                    CROSS JOIN LATERAL (SELECT count(*) FILTER (WHERE state = 'done') AS verified,
                            count(*) FILTER (WHERE state <> 'dropped') AS planned
                        FROM goals.tasks WHERE goal_id = g.goal_id) n
                    WHERE g.goal_id = i.item_id)
                WHEN 'task' THEN (SELECT json_build_object('n', t.n, 'purpose', t.purpose, 'done_when', t.done_when, 'after', t.after,
                    'runs', coalesce((SELECT json_agg(json_build_object(
                                'run', r.run_id, 'attempt', r.attempt, 'state', r.state, 'line', r.line,
                                'no_node', NO_NODE_PREDICATE, 'result', r.result, 'node', m.name,
                                'silent_since', CASE WHEN r.state = 'running' AND r.node_id IS NOT NULL
                                        AND r.lease_until < now() - make_interval(secs => ",
            $hold,
            ")
                                    THEN floor(extract(epoch FROM m.seen_at))::bigint END,
                                'at', floor(extract(epoch FROM r.state_at))::bigint,
                                'pull_request', r.pull_request,
                                'artifacts', ARRAY(SELECT a.name FROM goals.artifacts a
                                                   WHERE a.run_id = r.run_id ORDER BY a.name))
                            ORDER BY r.attempt)
                        FROM goals.runs r LEFT JOIN public.nodes m USING (node_id)
                        WHERE r.task_id = t.task_id), '[]'))
                    FROM goals.tasks t WHERE t.task_id = i.item_id)
                ELSE (SELECT (jsonb_build_object('options', w.options, 'reason', w.why,
                          'material', w.material, 'answer', w.answer, 'note', w.note,
                          'answered_by', w.ended_by, 'answer_source', w.answer_source, 'opened_by', w.opened_by,
                          'judgement', w.judgement,
                          -- It went ahead on its recommendation and no answer of the person's replaced that yet: in its
                          -- goal's session (open), or ended by the core in a conversation (lina#709). The gate (an
                          -- approval, a matching of accounts) never goes ahead: todos_gated_wait's own terms.
                          'went_ahead', coalesce(w.approval IS NULL AND w.once_key IS DISTINCT FROM 'linking'
                              AND coalesce(w.once_key, '') NOT LIKE 'question:%:approval:%'
                              AND (goals.went_ahead(w.todo_id)
                                   OR (w.ended_by = 'core' AND w.recommend <> '' AND w.answer = w.recommend)), false),
                          'endable',
                          (w.opened_by = 'person'
                           OR (cardinality(w.options) = 0 AND NOT w.judgement
                               AND NOT starts_with(coalesce(w.once_key, ''), 'question:')
                               AND w.once_key IS DISTINCT FROM 'linking'
                               AND (w.goal_id IS NULL OR g.state IN ('done', 'stopped')))))
                          || CASE WHEN w.recommend <> '' THEN jsonb_build_object('recommend', w.recommend)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.once_key ~ '^decision:[1-9][0-9]*$'
                                  THEN jsonb_build_object('decision', substr(w.once_key, 10)::bigint)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.approval IS NOT NULL THEN jsonb_build_object('approval', w.approval)
                                  ELSE '{}'::jsonb END)::json
                      FROM goals.todos w
                      LEFT JOIN goals.goals g ON g.goal_id = w.goal_id
                      WHERE w.todo_id = i.item_id)
            END)
        FROM goals.items i"
        )
    };
}

macro_rules! item_filter {
    () => {
        " WHERE ($1::boolean = false OR i.on_person)
            AND ($2::text IS NULL OR (NOT i.on_person AND coalesce(i.doer, i.agent) = $2::text))
            AND ($3::uuid IS NULL OR i.conversation_id = $3::uuid)"
    };
}

fn with_no_node(sql: &str) -> String {
    sql.replace("NO_NODE_PREDICATE", no_node())
}

static ITEMS: LazyLock<String> = LazyLock::new(|| {
    with_no_node(concat!(
        item_select!("$4"),
        item_filter!(),
        " AND ($3::uuid IS NOT NULL OR i.state NOT IN ('done', 'dropped'))
    ORDER BY NOT i.on_person, coalesce(i.doer, i.agent), i.due NULLS LAST, i.born, i.n, i.item_id"
    ))
});
static FINISHED: LazyLock<String> = LazyLock::new(|| {
    with_no_node(concat!(
        item_select!("$5"),
        item_filter!(),
        " AND i.state IN ('done', 'dropped') ORDER BY i.since DESC, i.item_id LIMIT $4"
    ))
});
static ITEM: LazyLock<String> =
    LazyLock::new(|| with_no_node(concat!(item_select!("$2"), " WHERE i.item_id = $1")));
const AGENT_SERVED: &str =
    "SELECT EXISTS (SELECT FROM world.agent_list WHERE id = $1 AND model IS NOT NULL)";
const MACHINES: &str = "SELECT m.name, m.keeper, m.token_sha256 IS NOT NULL,
        floor(extract(epoch FROM m.seen_at))::bigint,
        coalesce((m.facts->>'slots')::int, 0),
        (SELECT count(*) FROM goals.runs r WHERE r.node_id = m.node_id AND r.state = 'running'),
        CASE WHEN jsonb_typeof(m.tools) = 'object' THEN (
            SELECT coalesce(json_agg(json_build_object(
                'name', k,
                'state', CASE WHEN m.failing ? k THEN 'failing' ELSE 'passing' END,
                'failure', CASE WHEN m.failing ? k THEN json_build_object(
                    'kind', m.failing->k->'kind', 'exitCode', m.failing->k->'exit_code',
                    'tail', m.failing->k->'tail', 'since', m.failing->k->'since') END,
                'signIn', (SELECT a.state FROM public.node_asks a
                           WHERE a.node_id = m.node_id AND a.action = 'sign-in' AND a.target = k
                             AND a.ended_at IS NOT NULL ORDER BY a.ended_at DESC LIMIT 1),
                'signingIn', EXISTS (SELECT 1 FROM public.node_asks a
                                     WHERE a.node_id = m.node_id AND a.action = 'sign-in' AND a.target = k
                                       AND a.ended_at IS NULL))
                ORDER BY k), '[]')
            FROM (SELECT jsonb_object_keys(m.tools) UNION SELECT jsonb_object_keys(m.failing)) AS named(k))
        ELSE '[]' END,
        m.facts->>'os', m.facts->>'arch', (m.facts->>'cpus')::int, (m.facts->>'memory')::bigint,
        (m.facts->>'steady')::boolean, (m.facts->>'fast_link')::boolean,
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'unconfined') = 'array' THEN m.facts->'unconfined' ELSE '[]' END)),
        ARRAY(SELECT jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(m.facts->'user_setup') = 'array' THEN m.facts->'user_setup' ELSE '[]' END)),
        (SELECT coalesce(json_agg(json_build_object(
                'index', g->'index', 'memory', g->'memory',
                'busy', EXISTS (SELECT 1 FROM goals.runs r
                                WHERE r.node_id = m.node_id AND r.state = 'running'
                                  AND r.gpu = (g->>'index')::bigint))
                ORDER BY (g->>'index')::bigint), '[]')
            FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(m.facts->'gpus') = 'array' THEN m.facts->'gpus' ELSE '[]' END) AS g)
    FROM public.nodes m WHERE m.removed_at IS NULL ORDER BY m.name";
const AGENTS: &str = "SELECT id, name, specialty, last_message_at, model, reasoning_effort, color FROM world.agent_list ORDER BY id";
const PERSON: &str = "SELECT lina_agent, watch_agent, name FROM world.person";
const TOLD: &str = "SELECT keeper, what, once_key, coalesce(answer, ''), approval FROM goals.todos
    WHERE todo_id = $1 AND (once_key IS NOT NULL OR (goal_id IS NULL AND opened_by = 'agent'))";
const WENT: &str = "SELECT keeper, what, once_key, coalesce(answer, ''), approval FROM goals.todos WHERE todo_id = $1";
const KEEPER: &str = "SELECT keeper FROM goals.todos WHERE todo_id = $1";
const OPEN_RAISED: &str = "SELECT todo_id FROM goals.todos WHERE state = 'open' AND starts_with(once_key, $1) ORDER BY created_at, todo_id";

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Item(serde_json::Value);

impl Item {
    fn endable(&self) -> bool {
        self.0
            .pointer("/todo/endable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn read(mut row: Value) -> Self {
        for run in row
            .pointer_mut("/task/runs")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let kept = run
                .get("line")
                .and_then(Value::as_str)
                .filter(|l| !l.is_empty())
                .map(str::to_owned);
            let result = run.as_object_mut().and_then(|run| run.remove("result"));
            let stands = result
                .as_ref()
                .and_then(Value::as_str)
                .and_then(RunResult::parse)
                .map(|r| r.stands);
            run["line"] = kept.or(stands).into();
        }
        // An approval to-do carries its words, so every client shows the same line (lina#323).
        if let Some(approval) = row.pointer_mut("/todo/approval")
            && let Some(words) = words::of_approval(approval)
        {
            approval["words"] = serde_json::json!(words);
        }
        Self(row)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Filter<'a> {
    pub on_person: bool,
    pub agent: Option<&'a AgentId>,
    pub conversation: Option<Uuid>,
    pub finished: Option<i64>,
    pub hold: Duration,
}

#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub specialty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<f64>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Default)]
pub struct Person {
    pub lina_agent: Option<String>,
    pub watch_agent: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Machine {
    pub name: String,
    pub keeper: String,
    pub joined: bool,
    #[serde(rename = "seenAt")]
    pub seen_at: Option<i64>,
    pub cap: i32,
    pub running: i64,
    pub tools: Value,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpus: Option<i32>,
    pub memory: Option<i64>,
    pub steady: Option<bool>,
    #[serde(rename = "fastLink")]
    pub fast_link: Option<bool>,
    pub unconfined: Vec<String>,
    #[serde(rename = "userSetup")]
    pub user_setup: Vec<String>,
    pub gpus: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub keeper: AgentId,
    pub what: String,
    pub once_key: Option<String>,
    pub answer: String,
    pub approval: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    NotStarted,
    Running,
    Waiting,
    Stopped,
    Stuck,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stand {
    pub reading: Reading,
    pub detail: Vec<String>,
    pub since: SystemTime,
}

pub async fn stand(tx: &Transaction<'_>, goal: GoalId) -> Result<Option<Stand>, StoreError> {
    let Some(row) = tx.query_opt(STAND, &[&goal.0]).await? else {
        return Ok(None);
    };
    let reading = match row.get::<_, &str>(0) {
        "not_started" => Reading::NotStarted,
        "running" => Reading::Running,
        "waiting" => Reading::Waiting,
        "stopped" => Reading::Stopped,
        "stuck" => Reading::Stuck,
        "done" => Reading::Done,
        other => unreachable!("goals.goal_stand has no reading {other}"),
    };
    Ok(Some(Stand {
        reading,
        detail: row.get(1),
        since: row.get(2),
    }))
}

pub async fn items(tx: &Transaction<'_>, filter: &Filter<'_>) -> Result<Vec<Item>, StoreError> {
    let (agent, hold) = (filter.agent.map(AgentId::as_str), filter.hold.as_secs_f64());
    let rows = match filter.finished {
        Some(limit) => {
            tx.query(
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
            tx.query(
                ITEMS.as_str(),
                &[&filter.on_person, &agent, &filter.conversation, &hold],
            )
            .await?
        }
    };
    Ok(rows.iter().map(|row| Item::read(row.get(0))).collect())
}

pub(super) async fn todo_endable(tx: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    Ok(item(tx, todo.0, Duration::ZERO)
        .await?
        .is_some_and(|i| i.endable()))
}

pub async fn item(
    tx: &Transaction<'_>,
    id: Uuid,
    hold: Duration,
) -> Result<Option<Item>, StoreError> {
    Ok(
        query_opt_col(tx, ITEM.as_str(), &[&id, &hold.as_secs_f64()])
            .await?
            .map(Item::read),
    )
}

pub async fn agent_served(tx: &Transaction<'_>, agent: &AgentId) -> Result<bool, StoreError> {
    query_col(tx, AGENT_SERVED, &[&agent.as_str()]).await
}

pub async fn person(tx: &Transaction<'_>) -> Result<Person, StoreError> {
    Ok(tx
        .query_opt(PERSON, &[])
        .await?
        .map_or_else(Person::default, |r| Person {
            lina_agent: r.get(0),
            watch_agent: r.get(1),
            name: r.get(2),
        }))
}

pub async fn agents(tx: &Transaction<'_>) -> Result<Vec<Agent>, StoreError> {
    query_map(tx, AGENTS, &[], |r| Agent {
        id: r.get(0),
        name: r.get(1),
        specialty: r.get(2),
        last_message_at: r.get(3),
        model: r.get(4),
        reasoning_effort: r.get(5),
        color: r.get(6),
    })
    .await
}

pub async fn machines(tx: &Transaction<'_>) -> Result<Vec<Machine>, StoreError> {
    query_map(tx, MACHINES, &[], |r| Machine {
        name: r.get(0),
        keeper: r.get(1),
        joined: r.get(2),
        seen_at: r.get(3),
        cap: r.get(4),
        running: r.get(5),
        tools: r.get(6),
        os: r.get(7),
        arch: r.get(8),
        cpus: r.get(9),
        memory: r.get(10),
        steady: r.get(11),
        fast_link: r.get(12),
        unconfined: r.get(13),
        user_setup: r.get(14),
        gpus: r.get(15),
    })
    .await
}

pub async fn todo_told(tx: &Transaction<'_>, todo: TodoId) -> Result<Option<Told>, StoreError> {
    told(tx, TOLD, todo).await
}

/// Any to-do a question went ahead on, a goal's included (crate::goals::go_ahead).
pub async fn todo_went(tx: &Transaction<'_>, todo: TodoId) -> Result<Option<Told>, StoreError> {
    told(tx, WENT, todo).await
}

async fn told(tx: &Transaction<'_>, sql: &str, todo: TodoId) -> Result<Option<Told>, StoreError> {
    Ok(tx.query_opt(sql, &[&todo.0]).await?.map(|r| Told {
        keeper: AgentId::new(r.get::<_, String>(0)),
        what: r.get(1),
        once_key: r.get(2),
        answer: r.get(3),
        approval: r.get(4),
    }))
}

pub async fn todo_keeper(
    tx: &Transaction<'_>,
    todo: TodoId,
) -> Result<Option<AgentId>, StoreError> {
    Ok(query_opt_col::<String>(tx, KEEPER, &[&todo.0])
        .await?
        .map(AgentId::new))
}

pub async fn todos_raised(tx: &Transaction<'_>, prefix: &str) -> Result<Vec<TodoId>, StoreError> {
    query_map(tx, OPEN_RAISED, &[&prefix], |row| TodoId(row.get(0))).await
}
