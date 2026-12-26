//! Runs (task attempts), their state machine, and notes left for running runs.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::private_kits::RunKitPin;
use super::{
    Claim, Content, Decision, GoalId, Kind, Origin, RunId, TaskId, TaskNeeds, acts,
    browser_profiles, decision_add, emit, event, exec, exec_hit, lock, query_map, query_opt_col,
};
use crate::goals::recovery::Cause;
use crate::goals::run_result::{self, Outcome as ReportOutcome, RunResult};
use crate::goals::{self, EndedBy, NewTodo, OpenedBy, RunAnswer, TodoId, node_tools};
use crate::nodes::{self, MachineId};
use crate::permissions::{outward, redact, secrets, write_grant};
use crate::store::{AgentId, StoreError, Transaction};
use crate::world::agent::requested_model;

mod placement;
pub(crate) mod wake;
use placement::Fleet;

pub(super) const CORE: &str = "core";

/// How many runs a node or the core is working on.
pub async fn running_runs(client: &tokio_postgres::Client) -> Result<i64, tokio_postgres::Error> {
    let sql = "SELECT count(*) FROM goals.runs WHERE state IN ('running', 'checking')";
    Ok(client.query_one(sql, &[]).await?.get(0))
}

const LIMIT: &str = "usage limit";
/// The cause of a run the core stopped for writing no activity (crate::goals::stall).
pub(super) const STALLED: &str = "stalled";
const PIN_HOLD: &str = "interval '5 minutes'";
pub(super) const LIMIT_WAIT_FLOOR: Duration = Duration::from_secs(60);
// Allow four five-hour reset windows, but stop before a multi-day wait.
pub(super) const LIMIT_WAIT_TOTAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Default review window after any run reports `result: done` (lina#1998, #1821).
pub const REVIEW_WINDOW: Duration = Duration::from_secs(5 * 60);

/// How long a done report stays open for objection or re-check before completing:
/// `LINA_REVIEW_WINDOW_SECS`, five minutes when unset (matching `question_wait`).
pub fn review_window() -> Duration {
    let secs = std::env::var("LINA_REVIEW_WINDOW_SECS")
        .ok()
        .and_then(|s| s.trim().parse().ok());
    Duration::from_secs(secs.unwrap_or(REVIEW_WINDOW.as_secs()))
}

/// The conditions of a new attempt. The person's answers are not in its brief (lina#573), so they are a condition of
/// their own.
static CONDITIONS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT g.goal_id, g.agent, t.n,
        jsonb_build_object('kit', coalesce(t.needs->>'work_kit', g.work_kit, t.kind), 'skills', t.skills, 'version', t.needs->>'skills',
            'brief_sha256', encode(sha256(convert_to($2, 'UTF8')), 'hex'),
            'answers_sha256', {},
            'repo', t.repo, 'base', t.base, 'branch_n', t.branch_n,
            'access_sha256', encode(sha256(convert_to(jsonb_build_array(
                ARRAY(SELECT DISTINCT p FROM jsonb_array_elements_text(t.needs #> '{{joined,permissions}}') p ORDER BY p),
                ARRAY(SELECT DISTINCT s FROM jsonb_array_elements(t.secrets) s ORDER BY s)
            )::text, 'UTF8')), 'hex'))
            || coalesce((SELECT jsonb_build_object('inputs_sha256', encode(sha256(convert_to(
                    jsonb_agg(jsonb_build_array(i.after_n, a.name, encode(a.sha256, 'hex')) ORDER BY i.after_n, a.name)::text,
                    'UTF8')), 'hex'))
                FROM goals.step_inputs i JOIN goals.artifacts a ON a.run_id = i.source_run
                WHERE i.task_id = t.task_id AND {} HAVING count(*) > 0), '{{}}') AS fingerprint,
        failed.fingerprint, failed.failure_kind
    FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    LEFT JOIN LATERAL (SELECT fingerprint, failure_kind FROM goals.runs WHERE task_id = t.task_id
        AND state = 'rejected' AND failure_kind IS DISTINCT FROM 'lost' ORDER BY attempt DESC LIMIT 1) failed ON true
    WHERE t.task_id = $1 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND (t.branch_holder = 'run' OR ($3 = 'person' AND t.handed_head IS NOT NULL))
      AND NOT EXISTS (SELECT FROM goals.runs WHERE task_id = t.task_id AND state IN ('queued','running','checking','unverified'))",
        super::answers::GIVEN_SHA256,
        super::steps::takes_files!()
    )
});
const QUEUE: &str = "INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, fingerprint, branch_n, pin,
        kit_origin, private_kit_id, private_kit_version, private_kit_hash, plan_version, definition, definition_why)
    SELECT $1, t.task_id, (SELECT coalesce(max(attempt), 0) + 1 FROM goals.runs WHERE task_id = t.task_id), $3, $4, $5, $6,
        t.branch_n, g.pinned_node_id, $9, $10, $11, $12,
        (SELECT max(version) FROM goals.plan_versions v WHERE v.goal_id = g.goal_id),
        CASE WHEN NOT starts_with($3, t.brief) THEN 'revised'
             WHEN t.needs ? 'replaces' THEN 'replacement' ELSE 'saved' END,
        CASE WHEN NOT starts_with($3, t.brief)
                 THEN format('the saved definition of task %s with the brief revised for a retry', t.n)
             WHEN t.needs ? 'replaces'
                 THEN format('the saved definition of task %s, which replaced task %s', t.n, t.needs ->> 'replaces')
             ELSE format('the saved definition of task %s, which nothing has replaced', t.n) END
    FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $2 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND (t.branch_holder = 'run' OR ($4 = 'person' AND t.handed_head IS NOT NULL))
      AND g.limit_reason IS NULL AND g.wakes < $7
      AND (SELECT count(*) FROM goals.runs r JOIN goals.tasks part USING (task_id)
           WHERE part.goal_id = g.goal_id AND r.state_at >= g.state_at) < $8
    ON CONFLICT (task_id) WHERE state IN ('queued','running','checking','unverified') DO NOTHING
    RETURNING (SELECT goal_id FROM goals.tasks WHERE task_id = $2)";

// A running claim with no offer predates 0301. Mark new claims even before reserve fills the offer.
fn claim_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let where_queued = queued_match();
        let gpu_for = gpu_for_sql("m", "task.needs->'joined'", "$6", "r");
        format!(
            "UPDATE goals.runs r SET state = 'running', node_id = $1, claim = gen_random_uuid(),
        claim_generation = r.claim_generation + 1, restored_claim = NULL, resume_pins = NULL, start_accepted=false, runtime_offer='{{}}'::jsonb,
        lease_until = stamp.claimed_at + make_interval(secs => $3), tool = coalesce(r.tool, $7), state_at = stamp.claimed_at,
        line = CASE WHEN r.activity_at IS NOT NULL OR coalesce(r.tool, $7) = 'lina-engine' THEN '{working}' ELSE r.line END,
        gpu = {gpu_for}, reservation = $8, requeue_reason = NULL, delivered_rules = NULL,
        cause = CASE WHEN r.limit_until IS NOT NULL THEN '' ELSE r.cause END
    FROM goals.tasks task, {nodes} m, (SELECT clock_timestamp() AS claimed_at) stamp
    WHERE r.run_id = (
        SELECT q.run_id FROM goals.runs q JOIN goals.tasks t USING (task_id), {nodes} f
        WHERE {where_queued}
        ORDER BY q.state_at FOR UPDATE OF q SKIP LOCKED LIMIT 1)
      AND task.task_id = r.task_id AND m.node_id = $1
    RETURNING r.run_id, r.claim, r.task_id, r.brief, r.tool, task.goal_id, task.repo, task.base,
        task.skills, task.secrets, r.gpu, r.branch_n,
        CASE WHEN r.started_by = 'person' AND task.branch_holder = 'owner' THEN task.handed_head END,
        r.resume_revision IS NULL OR r.tool IS DISTINCT FROM 'lina-engine',
        task.brief, CASE WHEN r.started_by = 'person' THEN task.branch_start END,
        r.claim_generation",
            nodes = nodes::REGISTRY_FACTS,
            working = super::activity::run_line!(working)
        )
    });
    SQL.as_str()
}

/// Queued runs, oldest first. The claim statement checks the machine; `task_held` decides which one starts, so a
/// held task does not hide a later run.
fn claim_candidates_sql() -> &'static str {
    "SELECT q.run_id, t.task_id, t.needs, q.tool, t.brief AS task_brief, q.brief,
            q.requeue_from,q.requeue_count,
            (q.started_by='person' OR coalesce(q.tool='shell',false)) AS ops,
            q.state_at <= now() - interval '20 seconds' AS aged,
            q.started_runtime IS NULL AND q.limit_waited > interval '0' AS legacy_wait
        FROM goals.runs q JOIN goals.tasks t USING (task_id)
        WHERE q.state = 'queued' AND q.not_before <= now() AND t.doer IS NULL
          AND ($5 OR q.requeue_count=0 OR (q.requeue_count=1 AND q.requeue_from<>$6))
          AND NOT EXISTS (SELECT FROM goals.goals g WHERE g.goal_id = t.goal_id AND g.limit_reason IS NOT NULL)
          AND ($1::uuid IS NULL OR q.run_id = $1)
          AND ($2 OR cardinality(t.skills) = 0)
          AND (q.started_runtime->>'node' = $3 OR (q.started_runtime IS NULL AND $4))
        ORDER BY CASE WHEN $5 THEN (q.started_by='person' OR coalesce(q.tool='shell',false)) END DESC, q.state_at"
}

fn queued_match() -> String {
    let fit = machine_can_take(
        &tools_object("$2"),
        "f.facts",
        "f.os_only",
        "q.tool",
        "t.needs->'joined'",
    );
    let pin = pin_allows_claim("q", "t", "$1");
    let write = write_grant::allows_claim_sql("t.task_id", "f.node_id", "q");
    let browser = browser_profiles::allows_claim_sql("t", "f.node_id", "f.facts");
    let gpu_ready = gpu_ready_sql("f", "t.needs->'joined'", "$6", "q");
    format!(
        "f.node_id = $1 AND q.state = 'queued' AND q.not_before <= now() AND t.doer IS NULL
          AND ($8::jsonb IS NOT NULL OR q.requeue_count=0 OR (q.requeue_count=1 AND q.requeue_from<>$1))
          AND ($8::jsonb IS NOT NULL OR NOT EXISTS (
              SELECT FROM goals.runs occupied WHERE occupied.node_id = f.node_id
                AND (occupied.state = 'running' OR occupied.exit_claim_hash IS NOT NULL)
              HAVING bool_or(occupied.exit_claim_hash IS NOT NULL)
                 AND sum(CASE WHEN occupied.gpu IS NULL THEN 1 ELSE (f.facts->>'gpu_slots')::bigint END)
                     >= (f.facts->>'slots')::bigint))
          AND NOT EXISTS (SELECT FROM goals.goals g WHERE g.goal_id = t.goal_id AND g.limit_reason IS NOT NULL)
          AND {fit}
          AND {pin}
          AND {write}
          AND {browser}
          AND ($4::uuid IS NULL OR q.run_id = $4)
          AND ($5 OR cardinality(t.skills) = 0)
          AND {gpu_ready}"
    )
}

/// Eligibility comes before node preference (lina#1245): a run's `pin` holds it for `PIN_HOLD`
/// only while the pinned node is active and eligible to take this run. A node that gets no new work is eligible only
/// for a run that has started. A browser profile is on one node, so a run that names one goes there whatever its goal is
/// pinned to.
/// A refused start advances `state_at`, but the resume window still starts at the quota reset.
pub(crate) fn pin_allows_claim(run: &str, task: &str, node: &str) -> String {
    let pinned_fit = machine_can_take(
        "pinned.tools",
        "pinned.facts",
        "pinned.os_only",
        &format!("{run}.tool"),
        &format!("{task}.needs->'joined'"),
    );
    let takes = nodes::takes_new_work_sql("pinned.facts");
    let pinned_eligible = nodes::active_node_exists_sql(
        &format!("{run}.pin"),
        &format!("({run}.started_runtime IS NOT NULL OR {takes}) AND {pinned_fit}"),
    );
    format!(
        "({run}.pin IS NULL OR {run}.pin = {node} OR {run}.requeue_from = {run}.pin OR {task}.needs->'browser' IS NOT NULL
            OR coalesce({run}.limit_until, {run}.state_at) <= now() - {PIN_HOLD}
            OR NOT {pinned_eligible})"
    )
}

const WITH_SKILLS: &str = "SELECT r.run_id, t.task_id, t.skills, t.needs, t.tool,
        r.limit_waited > interval '0', t.kind = 'code'
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'queued' AND r.kit_origin = 'bundled' AND cardinality(t.skills) > 0";
const NEEDS_SET: &str = "UPDATE goals.tasks t SET needs = $2
    FROM (SELECT needs FROM goals.tasks WHERE task_id = $1) AS was
    WHERE t.task_id = $1 AND was.needs->'joined' IS DISTINCT FROM $2::jsonb->'joined'
    RETURNING t.task_id";
const VERSION_SET: &str = "UPDATE goals.tasks SET needs = $2 WHERE task_id = $1";

fn open_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit = machine_can_take(
            &tools_object("$1"),
            "m.facts",
            "m.os_only",
            "t.tool",
            "t.needs->'joined'",
        );
        let gpu_ready = gpu_ready_sql("m", "t.needs->'joined'", "$4", "r");
        format!(
            "SELECT r.run_id, r.task_id, r.brief, t.tool, r.claim, t.goal_id, r.node_id,
        (NOT n.reported AND n.seen_at IS NULL OR n.seen_at IS NOT NULL AND n.seen_at < now() - make_interval(secs => $2)) AS node_quiet,
        floor(extract(epoch FROM now() - coalesce(CASE WHEN n.reported THEN n.seen_at END, r.lease_until)))::bigint AS quiet_seconds,
        t.brief AS task_brief,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        JOIN unnest($5::uuid[], $6::timestamptz[], $7::boolean[]) AS n(node_id, seen_at, reported) ON n.node_id = r.node_id,
        {nodes} m
    WHERE m.node_id = $3 AND r.state = 'running'
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND g.state = 'open' AND t.state = 'planned' AND t.doer IS NULL
      AND {fit}
      AND {gpu_ready}
      AND (r.lease_until < now() - make_interval(secs => $2)
               AND (NOT n.reported AND n.seen_at IS NULL OR n.seen_at < now() - make_interval(secs => $2))
           OR n.reported AND (n.seen_at IS NULL OR n.seen_at > r.lease_until)
               AND r.lease_until < now() - least(greatest(make_interval(secs => $2),
                   r.lease_until - r.state_at), interval '12 hours'))
    ORDER BY r.lease_until FOR UPDATE OF r SKIP LOCKED LIMIT 1",
            nodes = nodes::REGISTRY_FACTS
        )
    });
    SQL.as_str()
}

fn tools_object(tools: &str) -> String {
    format!(
        "(SELECT coalesce(jsonb_object_agg(tool, '{{}}'::jsonb), '{{}}'::jsonb) \
         FROM (SELECT DISTINCT tool FROM unnest({tools}::text[]) AS named(tool)) AS offered)"
    )
}

fn node_has_gpu_sql(facts: &str, needs: &str) -> String {
    format!(
        "(({needs}->>'gpu_memory' IS NULL AND {needs}->>'gpu_vendor' IS NULL) \
         OR EXISTS (SELECT 1 FROM jsonb_array_elements(\
             CASE WHEN jsonb_typeof({facts}->'gpus') = 'array' THEN {facts}->'gpus' ELSE '[]'::jsonb END\
         ) g \
         WHERE ({needs}->>'gpu_memory' IS NULL OR (g->>'memory')::numeric >= ({needs}->>'gpu_memory')::numeric) \
           AND ({needs}->>'gpu_vendor' IS NULL OR g->>'vendor' = {needs}->>'gpu_vendor')))"
    )
}

fn gpu_for_sql(node: &str, needs: &str, free: &str, run: &str) -> String {
    let cards = gpu_candidates_sql(node, needs, free, run);
    format!("({cards} LIMIT 1)")
}

fn gpu_candidates_sql(node: &str, needs: &str, free: &str, run: &str) -> String {
    let facts = format!("{node}.facts");
    format!(
        "SELECT (g->>'index')::bigint FROM jsonb_array_elements(\
             CASE WHEN jsonb_typeof({facts}->'gpus') = 'array' THEN {facts}->'gpus' ELSE '[]'::jsonb END\
         ) g \
         WHERE ({needs}->>'gpu_memory' IS NOT NULL OR {needs}->>'gpu_vendor' IS NOT NULL) \
           AND (g->>'index')::bigint = ANY ({free}) \
           AND NOT EXISTS (SELECT FROM goals.runs busy \
               WHERE (busy.state = 'running' OR busy.exit_claim_hash IS NOT NULL) AND busy.node_id = {node}.node_id \
                 AND busy.gpu = (g->>'index')::bigint AND busy.run_id <> {run}.run_id) \
           AND ({needs}->>'gpu_memory' IS NULL OR (g->>'memory')::numeric >= ({needs}->>'gpu_memory')::numeric) \
           AND ({needs}->>'gpu_vendor' IS NULL OR g->>'vendor' = {needs}->>'gpu_vendor') \
         ORDER BY (g->>'memory')::numeric, (g->>'index')::bigint"
    )
}

fn gpu_ready_sql(node: &str, needs: &str, free: &str, run: &str) -> String {
    let pick = gpu_for_sql(node, needs, free, run);
    format!(
        "(({needs}->>'gpu_memory' IS NULL AND {needs}->>'gpu_vendor' IS NULL) OR {pick} IS NOT NULL)"
    )
}

fn node_os_only_sql(facts: &str, os_only: &str, needs: &str) -> String {
    format!(
        "(NOT ({os_only} OR coalesce(({facts}->>'os_only')::boolean, false)) \
         OR ({needs}->>'os' IS NOT NULL AND {needs}->>'os' = {facts}->>'os'))"
    )
}

/// SQL predicate: whether a node with `tools`, `facts`, and `os_only` meets `run_tool` and `needs`.
pub(crate) fn machine_can_take(
    tools: &str,
    facts: &str,
    os_only: &str,
    run_tool: &str,
    needs: &str,
) -> String {
    let rows = tool_rows();
    let names = explicit_only_tools()
        .iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let plain = format!(
        "EXISTS (SELECT 1 FROM jsonb_object_keys(\
            CASE WHEN jsonb_typeof({tools}) = 'object' THEN {tools} ELSE '{{}}'::jsonb END\
         ) AS offered(name) WHERE offered.name <> ALL (ARRAY[{names}]::text[]))"
    );
    let offered = format!("jsonb_typeof({tools}) = 'object' AND ({tools}) ? {run_tool}");
    let row = if rows.is_empty() {
        "true".to_owned()
    } else {
        rows.iter()
            .map(|(n, j)| {
                let tool_needs = format!("'{j}'::jsonb");
                let gpu_fit = node_has_gpu_sql(facts, &tool_needs);
                format!(
                    "({run_tool} IS DISTINCT FROM '{n}' OR (goals.node_has({facts}, {tool_needs}) AND {gpu_fit}))"
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let gpu_fit = node_has_gpu_sql(facts, needs);
    let os_fit = node_os_only_sql(facts, os_only, needs);
    format!(
        "(CASE WHEN {run_tool} IS NULL THEN {plain} ELSE {offered} END AND goals.node_has({facts}, {needs}) AND {gpu_fit} AND {os_fit} AND ({row}))"
    )
}

fn explicit_only_tools() -> Vec<&'static str> {
    node_tools::TOOLS
        .iter()
        // An external agent is never a default either (lina#1826): a node offering only one takes no unnamed run.
        .filter(|t| {
            matches!(t.kind, node_tools::Kind::Machine | node_tools::Kind::Agent)
                || !t.needs.is_empty()
        })
        .map(|t| t.name)
        .collect()
}

fn tool_rows() -> Vec<(&'static str, String)> {
    node_tools::TOOLS
        .iter()
        .filter(|t| !t.needs.is_empty())
        .map(|t| {
            (
                t.name,
                serde_json::to_string(&t.needs)
                    .expect("tool needs serialize")
                    .replace('\'', "''"),
            )
        })
        .collect()
}

const RECOVERED: &str = "SELECT successor.run_id
    FROM goals.runs prior JOIN goals.tasks t USING (task_id)
    JOIN goals.runs successor ON successor.task_id = prior.task_id AND successor.attempt = prior.attempt + 1
    WHERE prior.run_id = $1 AND prior.state = 'cancelled' AND prior.cause = 'lost'
      AND prior.claim IS NULL AND prior.lease_until IS NULL AND prior.node_id IS NOT NULL
      AND successor.state IN ('queued', 'running') AND successor.started_by = 'rule'
      AND EXISTS (SELECT FROM goals.decisions d WHERE d.goal_id = t.goal_id AND d.origin = 'default' AND d.todo_id IS NULL
          AND d.data->>'kind' IN ('node_quiet', 'node_revoked')
          AND d.data @> jsonb_build_object('choice', 'requeue',
              'node_id', prior.node_id, 'task_id', prior.task_id, 'run_id', prior.run_id, 'next_run_id', successor.run_id))";
/// `quiet_seconds` counts from a contact only when this core heard it. The stored one can be the first of an earlier
/// core, long before the last, so without a report it counts from the end of the lease.
const QUIET: &str = "SELECT r.run_id, r.task_id, r.brief, t.tool, r.claim, t.goal_id, r.node_id,
        floor(extract(epoch FROM $1::timestamptz - coalesce(CASE WHEN n.reported THEN n.seen_at END, r.lease_until)))::bigint AS quiet_seconds,
        t.brief AS task_brief,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        JOIN unnest($3::uuid[], $4::timestamptz[], $5::boolean[]) AS n(node_id, seen_at, reported) ON n.node_id = r.node_id
    WHERE r.state = 'running' AND g.state = 'open' AND t.state = 'planned' AND t.doer IS NULL
      AND r.lease_until < $1 - make_interval(secs => $2)
      AND coalesce(n.seen_at, r.lease_until) < $1 - make_interval(secs => $2)
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending') FOR UPDATE OF r";
const REVOKED: &str = "SELECT r.run_id, r.task_id, r.brief, t.tool, r.claim, t.goal_id, r.node_id,
        t.brief AS task_brief,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'running' AND r.node_id = $1
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending') FOR UPDATE OF r";
const SILENT: &str =
    "SELECT r.run_id, r.task_id, r.brief, t.tool, r.claim, t.brief AS task_brief,
        r.kit_origin, r.private_kit_id, r.private_kit_version, r.private_kit_hash
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.state = 'running' AND r.node_id IS NOT NULL
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND r.lease_until < now() - make_interval(secs => $2) FOR UPDATE OF r";
const MOVE: &str = concat!("UPDATE goals.runs r SET state = $3, state_at = coalesce($12::timestamptz, now()), claim = NULL, lease_until = NULL, start_accepted=false,runtime_offer=NULL,
        exit_claim_hash = CASE WHEN $3 = 'cancelled' AND r.state = 'running' AND r.start_accepted
            AND r.runtime_offer->>'tracks_exit' = 'true'
            AND NOT (r.runtime_offer ? 'exited')
            THEN encode(sha256(uuid_send(r.claim)), 'hex') END,
        exit_confirmed = CASE WHEN $3 = 'cancelled' AND r.state = 'running' AND ", super::runtime::started!(), "
            THEN coalesce(r.runtime_offer ? 'exited', false) END,
        pause_wanted = CASE WHEN $3 = 'cancelled' AND r.state IN ('queued', 'running')
            THEN 'stopped' ELSE r.pause_wanted END,
        pause_observed = CASE WHEN $3 = 'cancelled' AND r.state IN ('queued', 'running') THEN
            CASE
                WHEN r.state = 'running' AND ", super::runtime::started!(), " AND (r.runtime_offer ? 'exited') THEN 'stopped'
                WHEN r.state = 'running' AND r.start_accepted AND r.runtime_offer->>'tracks_exit' = 'true' THEN 'running'
                WHEN r.state = 'running' AND ", super::runtime::started!(), " THEN 'unknown'
                ELSE 'stopped'
            END
            ELSE r.pause_observed END,
        pause_claim_generation = CASE WHEN $3 = 'cancelled' AND r.state IN ('queued', 'running')
            THEN r.claim_generation ELSE r.pause_claim_generation END,
        pause_requested_at = CASE WHEN $3 = 'cancelled' AND r.state IN ('queued', 'running')
            THEN coalesce($12::timestamptz, now()) ELSE r.pause_requested_at END,
        pause_confirmed_at = CASE WHEN $3 = 'cancelled' AND r.state IN ('queued', 'running') THEN
            CASE
                WHEN r.state = 'running' AND ", super::runtime::started!(), " AND (r.runtime_offer ? 'exited') THEN coalesce($12::timestamptz, now())
                WHEN r.state = 'running' AND ", super::runtime::started!(), " THEN NULL
                ELSE coalesce($12::timestamptz, now())
            END
            ELSE r.pause_confirmed_at END,
        unverified_cause = CASE WHEN $3 = 'unverified' THEN coalesce($4, r.cause) ELSE r.unverified_cause END,
        cause = coalesce($4, r.cause), verified_by = coalesce($5, r.verified_by),
        failure_kind = coalesce(r.failure_kind, $11),
        exit_code = coalesce($6, r.exit_code), result = coalesce($7, r.result), head = coalesce($8, r.head),
        review_deadline = CASE WHEN $13::float8 IS NOT NULL
            THEN coalesce($12::timestamptz, now()) + make_interval(secs => $13)
            ELSE r.review_deadline END,
        verification_outcome = coalesce($14, r.verification_outcome),
        verification_reason = CASE WHEN $14 IS NOT NULL THEN $15 ELSE r.verification_reason END,
        last_report_at = CASE WHEN $16::boolean
            THEN greatest(r.last_report_at, coalesce($12::timestamptz, clock_timestamp()))
            ELSE r.last_report_at END
    FROM goals.tasks t
    WHERE r.run_id = $1 AND r.state = ANY ($2) AND t.task_id = r.task_id
      AND ($9::uuid IS NULL OR r.claim = $9) AND (NOT $10 OR r.lease_until < now())
      AND ($3 NOT IN ('proven', 'accepted') OR r.review_objected_at IS NULL)
    RETURNING t.task_id, t.goal_id");
const WAITS: &str =
    "UPDATE goals.runs r SET state = 'queued', claim = NULL, lease_until = NULL, start_accepted=false,runtime_offer=NULL, tool = t.tool,
        node_id = NULL, gpu = NULL, not_before = $3, cause = $4, state_at = now(),
        pin = CASE WHEN $5 THEN r.node_id ELSE r.pin END,
        limit_until = CASE WHEN $5 THEN $3::timestamptz END,
        limit_waited = r.limit_waited
            + CASE WHEN $5 THEN greatest($3::timestamptz - now(), make_interval(secs => $6)) ELSE interval '0' END
    FROM goals.tasks t
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND t.task_id = r.task_id
      AND (NOT $5 OR r.limit_waited + greatest($3::timestamptz - now(), make_interval(secs => $6))
                     <= make_interval(secs => $7))
    RETURNING t.goal_id";
const LIMIT_SPENT: &str = "UPDATE goals.runs SET limit_until = $3, limit_spent = true,
        limit_waited = limit_waited + greatest($3::timestamptz - now(), make_interval(secs => $4))
    WHERE run_id = $1 AND claim = $2 AND state = 'running'";
const TASK_DONE: &str = "UPDATE goals.tasks SET state = 'done', state_at = now() WHERE task_id = $1 AND state = 'planned' RETURNING goal_id";
const NOTE_RUNNING: &str =
    "SELECT tool FROM goals.runs WHERE run_id = $1 AND state = 'running' FOR UPDATE";
const NOTE_LEAVE: &str = "INSERT INTO goals.run_notes (note_id, run_id, words) VALUES ($3, $1, $2)";
const NOTE_HAND: &str = "WITH handed AS (
        UPDATE goals.run_notes SET handed_at = now() WHERE run_id = ANY ($1) AND handed_at IS NULL AND outcome IS NULL
        RETURNING run_id, words, at, note_id)
    SELECT run_id, words, note_id FROM handed ORDER BY at, note_id";

str_enum!(enum State [Clone, Copy, PartialEq] {
    Queued => "queued", Running => "running", Checking => "checking", Unverified => "unverified",
    Proven => "proven", Accepted => "accepted", Rejected => "rejected", Cancelled => "cancelled",
});

str_enum!(pub enum StartedBy [Clone, Copy, Debug, PartialEq, Eq] {
    Plan => "plan", Rule => "rule", Agent => "agent", Person => "person",
});

#[derive(Clone, Copy, Debug)]
pub struct NewRun<'a> {
    pub brief: &'a str,
    pub started_by: StartedBy,
    pub tool: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub run: RunId,
    pub claim: Claim,
    pub claim_generation: i64,
    pub task: TaskId,
    pub goal: GoalId,
    pub brief: String,
    /// The task's original brief, kept beside `brief` so `shell` dispatch strips only suffixes appended after it.
    pub task_brief: String,
    /// The person's answers on the task, apart from the brief (lina#573).
    pub answers: Vec<RunAnswer>,
    pub tool: Option<String>,
    pub repo: Option<String>,
    /// `repo` is an area's name, and the node reads and pushes its repository through the core (lina#2084).
    pub repo_from_core: bool,
    pub base: Option<String>,
    pub skills: Vec<String>,
    pub secrets: Vec<secrets::Entry>,
    pub gpu: Option<u32>,
    /// The branch of a code task's run (lina#600).
    pub branch: Option<String>,
    /// The person held the branch before: the run starts only from it on origin, as the person pushed it.
    pub branch_pushed: bool,
    /// The commit the person handed their branch back at: the run starts only when origin's branch is there.
    pub branch_at: Option<String>,
    pub(crate) branch_start: Option<String>,
    /// The one path outside its folder the person allowed this run to write on this node (lina#403).
    pub write: Option<String>,
}

#[derive(Clone, Debug)]
pub struct WithSkills {
    pub run: RunId,
    pub task: TaskId,
    pub skills: Vec<String>,
    pub needs: TaskNeeds,
    pub tool: Option<String>,
    /// A resumed run must keep the skills it started with.
    pub resumes: bool,
    pub code: bool,
}

pub enum Wait<'a> {
    Limit,
    Unstarted(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lapsed {
    pub run: RunId,
    pub claim: Claim,
    pub task: TaskId,
    pub brief: String,
    pub task_brief: String,
    pub tool: Option<String>,
    pub kit: RunKitPin,
}

#[derive(Clone, Copy, Debug)]
pub struct End<'a> {
    pub cause: &'a str,
    pub exit_code: Option<i32>,
    pub result: Option<&'a str>,
    pub head: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check<'a> {
    Proven,
    /// Proven, with what proved it kept as the run's cause: the check and the evidence it read.
    ProvenOn(&'a str),
    Rejected(&'a str),
    Unverified(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupOutcome<'a> {
    Pending,
    Ok,
    Failed(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Noted {
    Left,
    NotRunning,
    NoNotes(String),
}

/// A note a poll hands to a running run: the goal session's words, or one answer of the person no claim of the run
/// gave, with the receipt of that version of the answer in `answer` (lina#1058).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunNote {
    pub note_id: Option<Uuid>,
    pub run: Uuid,
    pub words: String,
    /// The receipt of the answer the note hands, and the answer, which the node writes to the run's answers file.
    pub answer: Option<(Uuid, RunAnswer)>,
}

struct Move<'a> {
    leaves: &'a [State],
    enters: State,
    cause: Option<&'a str>,
    verified_by: Option<&'a str>,
    claim: Option<Claim>,
    lapsed: bool,
    end: Option<&'a End<'a>>,
    at: Option<SystemTime>,
    review_window_secs: Option<f64>,
    verification_outcome: Option<&'a str>,
    verification_reason: Option<&'a str>,
    /// Handing the branch back again does not mend the cause, so a run of a hand-back keeps it.
    keeps_cause: bool,
}

impl<'a> Move<'a> {
    fn to(leaves: &'a [State], enters: State) -> Self {
        Self {
            leaves,
            enters,
            cause: None,
            verified_by: None,
            claim: None,
            lapsed: false,
            end: None,
            at: None,
            review_window_secs: None,
            verification_outcome: None,
            verification_reason: None,
            keeps_cause: false,
        }
    }
    fn cause(mut self, cause: Option<&'a str>) -> Self {
        self.cause = cause;
        self
    }
    fn claim(mut self, claim: Claim) -> Self {
        self.claim = Some(claim);
        self
    }
    fn verified_by(mut self, by: Option<&'a str>) -> Self {
        self.verified_by = by;
        self
    }
    fn at(mut self, at: Option<SystemTime>) -> Self {
        self.at = at;
        self
    }
    fn review_window(mut self, window: Option<Duration>) -> Self {
        self.review_window_secs = window.map(|w| w.as_secs_f64());
        self
    }
    fn verification(mut self, outcome: &'a str, reason: Option<&'a str>) -> Self {
        self.verification_outcome = Some(outcome);
        self.verification_reason = reason;
        self
    }
}

/// A run of a hand-back whose task the person still holds: the core has not recorded that its node found their branch on
/// origin at the commit they handed it back at (lina#600).
const HELD_BACK: &str = "SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.started_by = 'person' AND t.branch_holder = 'owner'";
const NOT_HANDED: &str =
    "the core did not record the person's branch on origin at the commit they handed it back at";

const LOST: &str = "lost";
const ROUNDS: &str = "round_limit";
pub(super) const STOPPED_BY_PERSON: &str = "stopped by the person";
const BRANCH_TAKEN: &str = "the person took the branch over";

/// The code of a cause the core itself writes on a run, or None when `cause` is any other text. An agent's verdict can hold
/// the same words, so the caller checks that the core ended the run.
pub(super) fn recorded_cause(cause: &str) -> Option<&'static str> {
    match cause {
        LOST => Some("lost"),
        ROUNDS => Some("round_limit"),
        STOPPED_BY_PERSON => Some("stopped_by_person"),
        BRANCH_TAKEN => Some("branch_taken_by_person"),
        outward::REFUSED => Some("refused_by_person"),
        NOT_HANDED => Some("not_handed"),
        _ => None,
    }
}

/// Whether the person ended a run with this cause.
pub(super) fn by_person(cause: &str) -> bool {
    matches!(cause, STOPPED_BY_PERSON | BRANCH_TAKEN | outward::REFUSED)
}

/// What the cause of an unverified run holds when its execution failed.
pub(super) const EXECUTION_FAILURES: [&str; 6] = [
    "the run exited with code ",
    "the run did not exit cleanly",
    "the run has no exit code",
    "the run says it is blocked",
    "RESULT.md is missing or does not parse",
    "RESULT.md names no files",
];

fn is_unverified_execution_failure(cause: Option<&str>) -> bool {
    let Some(c) = cause else { return false };
    // Never count normal session-review waits ("... needs review ...") as execution failures.
    !c.contains("needs review") && EXECUTION_FAILURES.iter().any(|needle| c.contains(needle))
}

/// Every move of a run goes through here. A run that ends with an answer of the person it has not read is not
/// accepted (lina#1058): the core rejects it, and its follow-up's brief holds the answer. A run of a hand-back the
/// person still holds never reaches a check or a verdict, whichever way it ends (lina#600): it is cancelled, the branch
/// stays theirs, and they hand it back again.
async fn move_run(
    tx: &Transaction<'_>,
    run: RunId,
    m: Move<'_>,
) -> Result<Option<Entered>, StoreError> {
    if matches!(m.enters, State::Proven | State::Accepted | State::Rejected)
        && tx
            .query_opt(
                "SELECT 1 FROM goals.end_reports WHERE run_id=$1 AND state='unknown'",
                &[&run.0],
            )
            .await?
            .is_some()
    {
        return Ok(None);
    }
    let unread = if matches!(m.enters, State::Proven | State::Accepted) {
        unread_cause(tx, run).await?
    } else {
        None
    };
    let mut m = match &unread {
        Some(cause) => Move {
            enters: State::Rejected,
            cause: Some(cause.as_str()),
            verified_by: Some(CORE),
            verification_outcome: m.verification_outcome.map(|_| "rejected"),
            verification_reason: m.verification_outcome.map(|_| cause.as_str()),
            ..m
        },
        None => m,
    };
    if matches!(
        m.enters,
        State::Checking | State::Unverified | State::Rejected
    ) && tx.query_opt(HELD_BACK, &[&run.0]).await?.is_some()
    {
        // Handing back again does not mend a refused address either, so that cause stays too.
        let refused = super::branch::SIGN_IN_REFUSED;
        let cause = m.cause.filter(|cause| m.keeps_cause || *cause == refused);
        (
            m.enters,
            m.cause,
            m.verified_by,
            m.end,
            m.review_window_secs,
        ) = (
            State::Cancelled,
            cause.or(Some(NOT_HANDED)),
            None,
            None,
            None,
        );
    }
    let leaves: Vec<&str> = m.leaves.iter().map(|s| s.as_str()).collect();
    let failure = match m.enters {
        State::Rejected if m.lapsed => Some(Cause::Lost),
        State::Rejected if m.cause.is_some_and(|c| c.starts_with(STALLED)) => Some(Cause::Stalled),
        State::Rejected => Some(Cause::Other),
        State::Unverified => match m.cause {
            Some("authentication") => Some(Cause::Authentication),
            Some("permission denied") => Some(Cause::Permission),
            Some("executable not found") => Some(Cause::MissingBinary),
            Some(reason) if reason.starts_with(LIMIT) => Some(Cause::Limit),
            Some(reason) if reason.starts_with("timeout") => Some(Cause::Stalled),
            _ => None,
        },
        _ => None,
    };
    let prev: Option<(String, Option<String>, Option<String>)> = tx
        .query_opt(
            "SELECT state, unverified_cause, failure_kind FROM goals.runs WHERE run_id = $1",
            &[&run.0],
        )
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2)));
    let prev_recorded_failure = prev.as_ref().is_some_and(|(state, cause, failure)| {
        state == "unverified"
            && (failure
                .as_deref()
                .is_some_and(|f| f != Cause::Limit.as_str())
                || is_unverified_execution_failure(cause.as_deref()))
    });
    let Some(row) = tx
        .query_opt(
            MOVE,
            &[
                &run.0,
                &leaves,
                &m.enters.as_str(),
                &m.cause,
                &m.verified_by,
                &m.end.and_then(|e| e.exit_code),
                &m.end.and_then(|e| e.result),
                &m.end.and_then(|e| e.head),
                &m.claim.map(|c| c.0),
                &m.lapsed,
                &failure.map(Cause::as_str),
                &m.at,
                &m.review_window_secs,
                &m.verification_outcome,
                &m.verification_reason,
                &m.end.is_some(),
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    if m.enters == State::Cancelled {
        tx.execute("UPDATE goals.end_reports SET state='cancelled', payload=NULL WHERE run_id=$1 AND state='pending'", &[&run.0]).await?;
    }
    if m.leaves.contains(&State::Running) {
        acts::started_to_unknown(tx, run).await?;
    }
    emit(tx, Kind::Run, run.0, Some(row.get(1))).await?;
    if let Some(cause) = failure
        && cause != Cause::Lost
        && unread.is_none()
        && (m.verified_by.is_none() || m.verified_by == Some(CORE))
    {
        goals::line_set(tx, row.get(1), cause.line()).await?;
    }
    let ledger_failure = match failure {
        Some(Cause::Limit) => None,
        Some(cause) => Some(cause),
        None if m.enters == State::Unverified && is_unverified_execution_failure(m.cause) => {
            Some(Cause::Other)
        }
        None => None,
    };
    if let Some(cause) = ledger_failure
        && unread.is_none()
        && !(m.enters == State::Rejected && prev_recorded_failure)
    {
        let detail = m.cause.unwrap_or_else(|| cause.line());
        let sig = format!("{}:{}", cause.as_str(), m.cause.unwrap_or("").trim());
        let blockers = super::ledger::record_failure_for_goal(
            tx,
            GoalId(row.get(1)),
            &sig,
            cause.as_str(),
            detail,
        )
        .await?;
        if let Some(reason) = blockers.into_iter().next() {
            goals::line_set(tx, row.get(1), &reason).await?;
        }
    }
    Ok(Some(Entered {
        task: TaskId(row.get(0)),
        state: m.enters,
    }))
}

/// Where a move took a run, which may differ from where it was asked to go.
struct Entered {
    task: TaskId,
    state: State,
}

/// The cause of rejecting a run that would be accepted with answers of the person it has not read. It names each
/// question and leaves the answer to the follow-up's brief, so the answer reaches that run once.
async fn unread_cause(tx: &Transaction<'_>, run: RunId) -> Result<Option<String>, StoreError> {
    let questions = super::answers::unread(tx, run).await?;
    Ok((!questions.is_empty()).then(|| {
        let named: Vec<String> = questions.iter().map(|q| format!("\"{q}\"")).collect();
        format!(
            "the person answered {} after the run started, and the run did not read the answer",
            named.join(", ")
        )
    }))
}

async fn move_locked(tx: &Transaction<'_>, run: RunId, m: Move<'_>) -> Result<bool, StoreError> {
    lock(tx).await?;
    Ok(move_run(tx, run, m).await?.is_some())
}

async fn finish_run(tx: &Transaction<'_>, run: RunId, m: Move<'_>) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(entered) = move_run(tx, run, m).await? else {
        return Ok(false);
    };
    let task = entered.task;
    if matches!(entered.state, State::Proven | State::Accepted) {
        super::pull_request::enqueue(tx, run).await?;
    }
    if matches!(entered.state, State::Proven | State::Accepted)
        && let Some(goal) = query_opt_col(tx, TASK_DONE, &[&task.0]).await?
    {
        emit(tx, Kind::Task, task.0, Some(goal)).await?;
        super::steps::bind_inputs(tx, GoalId(goal)).await?;
    }
    if matches!(entered.state, State::Proven | State::Accepted) {
        super::ledger::sync_request_evidence_for_run(tx, run).await?;
        super::prepare::record_result(tx, run).await?;
        let goal_id: Uuid = tx
            .query_one(
                "SELECT goal_id FROM goals.tasks WHERE task_id = $1",
                &[&task.0],
            )
            .await?
            .get(0);
        super::ledger::record_progress_for_goal(tx, GoalId(goal_id)).await?;
        super::access::reopen_requests(tx, GoalId(goal_id)).await?;
    }
    Ok(true)
}

pub(super) async fn cancel(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    cancel_at(tx, run, None).await
}

pub(super) async fn cancel_at(
    tx: &Transaction<'_>,
    run: RunId,
    at: Option<SystemTime>,
) -> Result<(), StoreError> {
    move_run(
        tx,
        run,
        Move::to(&[State::Queued, State::Running], State::Cancelled).at(at),
    )
    .await?;
    Ok(())
}

/// Ends a live run of a task whose branch the person took over (lina#600).
pub(super) async fn cancel_taken(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    let live = [
        State::Queued,
        State::Running,
        State::Checking,
        State::Unverified,
    ];
    move_run(
        tx,
        run,
        Move::to(&live, State::Cancelled).cause(Some(BRANCH_TAKEN)),
    )
    .await?;
    Ok(())
}

/// Queues a run of a planned task. `None` when the task is not planned, has a run on its way, is handed to an agent,
/// waits for the person's answer on a to-do opened with it, or waits for the person's words on the vault items it
/// names (crate::goals::grounds).
pub async fn run_queue(
    tx: &Transaction<'_>,
    task: TaskId,
    new: NewRun<'_>,
) -> Result<Option<RunId>, StoreError> {
    Ok(match queue_attempt(tx, task, new, new.brief).await? {
        Admission::Queued(run) => Some(run),
        Admission::Unchanged(_)
        | Admission::SkillsUnavailable
        | Admission::Awaiting
        | Admission::Held
        | Admission::Blocked(_)
        | Admission::Unavailable => None,
    })
}

pub(crate) enum Admission {
    Queued(RunId),
    Unchanged(Option<TodoId>),
    SkillsUnavailable,
    /// Waits for the person's answer on a to-do opened in the plan call that added it, and for the goal session's
    /// turn that handles the answer (crate::goals::drive::task_held), or for a read by the goal's agent through a
    /// connection (crate::goals::connection).
    Awaiting,
    /// Waits for the person's words on a vault item it names (crate::goals::grounds).
    Held,
    /// The plan keeps the step from starting, for this reason (crate::goals::steps).
    Blocked(String),
    Unavailable,
}

pub(crate) async fn queue_attempt(
    tx: &Transaction<'_>,
    task: TaskId,
    new: NewRun<'_>,
    instruction: &str,
) -> Result<Admission, StoreError> {
    queue_attempt_with_kit(tx, task, new, instruction, None).await
}

pub(crate) async fn queue_attempt_with_kit(
    tx: &Transaction<'_>,
    task: TaskId,
    new: NewRun<'_>,
    instruction: &str,
    kit: Option<&RunKitPin>,
) -> Result<Admission, StoreError> {
    lock(tx).await?;
    if super::drive::task_held(tx, task).await? {
        return Ok(Admission::Awaiting);
    }
    if let Some(why) = super::steps::blocked(tx, task, new.started_by).await? {
        return Ok(Admission::Blocked(why));
    }
    // A task that names vault items is queued only on the person's own words for them (lina#572).
    if !super::grounds::clear(tx, task, false).await? {
        return Ok(Admission::Held);
    }
    if super::steps::asked_for(new.started_by) {
        super::steps::rebind_inputs(tx, task).await?;
    }
    let Some(row) = tx
        .query_opt(
            CONDITIONS.as_str(),
            &[&task.0, &instruction, &new.started_by.as_str()],
        )
        .await?
    else {
        return Ok(Admission::Unavailable);
    };
    let Some((model, effort)) = requested_model(tx, row.get(1)).await? else {
        return Ok(Admission::Unavailable);
    };
    let Json(mut fingerprint): Json<serde_json::Value> = row.get(3);
    fingerprint["model"] = model.into();
    fingerprint["effort"] = effort.into();
    let previous: Option<Json<serde_json::Value>> = row.get(4);
    let key = format!("retry:{}", task.0);
    if previous.as_ref().is_some_and(|last| last.0 == fingerprint) {
        let cause = Cause::recorded(row.get(5));
        let card = ask_for_change(tx, task, &row, &key, cause).await?;
        return Ok(Admission::Unchanged(card));
    }
    let run = RunId(Uuid::new_v4());
    let (kit_origin, private_kit_id, private_kit_version, private_kit_hash) = match kit {
        Some(RunKitPin::Private {
            kit_id,
            version,
            content_hash,
        }) => (
            "private",
            Some(*kit_id),
            Some(*version),
            Some(content_hash.as_str()),
        ),
        Some(RunKitPin::Plugin) => ("plugin", None, None, None),
        Some(RunKitPin::Bundled) | None => ("bundled", None, None, None),
    };
    let Some(goal) = query_opt_col(
        tx,
        QUEUE,
        &[
            &run.0,
            &task.0,
            &new.brief,
            &new.started_by.as_str(),
            &new.tool,
            &Json(fingerprint),
            &super::drive::LIMITS.wakes,
            &super::drive::LIMITS.runs,
            &kit_origin,
            &private_kit_id,
            &private_kit_version,
            &private_kit_hash,
        ],
    )
    .await?
    else {
        return Ok(Admission::Unavailable);
    };
    super::steps::keep_inputs(tx, run).await?;
    if previous.is_some() && let Some(todo) = query_opt_col(tx,
        "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open' AND task_id = $2", &[&key, &task.0]).await? {
        goals::todo_close(tx, TodoId(todo), None, EndedBy::Core, None).await?;
    }
    emit(tx, Kind::Run, run.0, Some(goal)).await?;
    Ok(Admission::Queued(run))
}

async fn ask_for_change(
    tx: &Transaction<'_>,
    task: TaskId,
    row: &Row,
    key: &str,
    cause: Cause,
) -> Result<Option<TodoId>, StoreError> {
    let goal = GoalId(row.get(0));
    let agent = AgentId::new(row.get::<_, String>(1));
    let n: i32 = row.get(2);
    let new = NewTodo {
        goal: Some(goal),
        task: Some(task),
        what: &format!("What should change before task {n} runs again?"),
        why: &format!(
            "{} The same conditions would repeat the last attempt.",
            cause.line()
        ),
        recommend: "",
        material: "",
        once_key: Some(key),
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let card = goals::todo_open(tx, &agent, new).await?;
    if card.is_some() {
        goals::line_set(tx, goal.0, new.why).await?;
    }
    Ok(card)
}

pub async fn run_claim(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    claim_queued(
        tx,
        machine,
        tools,
        free_gpus,
        lease,
        None,
        Availability {
            fleet: None,
            skills: true,
            build: crate::VERSION,
            backed_off: None,
        },
    )
    .await
}

/// Like [`run_claim`], restricted to skill-less tasks when the core's skills folder could not be read.
pub async fn run_claim_without_skills(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    claim_queued(
        tx,
        machine,
        tools,
        free_gpus,
        lease,
        None,
        Availability {
            fleet: None,
            skills: false,
            build: crate::VERSION,
            backed_off: None,
        },
    )
    .await
}

pub async fn run_take(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    hold: Duration,
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    take_with_contacts(tx, machine, tools, free_gpus, hold, lease, None).await
}

pub(crate) async fn take_with_contacts(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    hold: Duration,
    lease: Duration,
    reports: Option<(&nodes::Contacts, Option<&Fleet>, &str)>,
) -> Result<Option<Claimed>, StoreError> {
    lock(tx).await?;
    let free = indexes(free_gpus);
    let times = nodes::last_polls(tx, reports.map(|(contacts, ..)| contacts)).await?;
    let Some(row) = tx
        .query_opt(
            open_sql(),
            &[
                &tools,
                &hold.as_secs_f64(),
                &machine.0,
                &free,
                &times.ids,
                &times.seen,
                &times.reported,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    let next = if row.get("node_quiet") {
        recover_quiet(tx, &row).await?
    } else {
        let abandoned = lapsed(&row);
        run_lost(tx, abandoned.run).await?;
        queue_again(tx, &abandoned).await?
    };
    let Some(next) = next else { return Ok(None) };
    claim_queued(
        tx,
        machine,
        tools,
        free_gpus,
        lease,
        Some(next),
        Availability {
            fleet: reports.and_then(|(_, fleet, _)| fleet),
            skills: true,
            build: reports.map_or(crate::VERSION, |(.., build)| build),
            backed_off: None,
        },
    )
    .await
}

pub(crate) struct Availability<'a> {
    pub fleet: Option<&'a Fleet>,
    pub skills: bool,
    pub build: &'a str,
    pub backed_off: Option<&'a std::collections::HashSet<(Uuid, Uuid)>>,
}

async fn candidates(
    tx: &Transaction<'_>,
    machine: MachineId,
    only: Option<RunId>,
    Availability {
        skills,
        build,
        fleet,
        backed_off,
    }: Availability<'_>,
) -> Result<(Vec<Row>, Option<placement::Queue>), StoreError> {
    let only = only.map(|r| r.0);
    let candidates = tx
        .query(
            claim_candidates_sql(),
            &[
                &only,
                &skills,
                &build,
                &nodes::window::takes(build),
                &fleet.is_some(),
                &machine.0,
            ],
        )
        .await?;
    let placement = match fleet {
        Some(fleet) if !candidates.is_empty() => {
            Some(placement::Queue::new(tx, machine, fleet, &candidates, backed_off).await?)
        }
        _ => None,
    };
    Ok((candidates, placement))
}

/// Whether the node is not given the task's queued run now. The run can have waited long: for a node, a usage limit or a
/// drained one. What it needs may be gone.
pub(crate) async fn held_queued(
    tx: &Transaction<'_>,
    task: TaskId,
    machine: MachineId,
) -> Result<bool, StoreError> {
    Ok(super::drive::task_held(tx, task).await?
        || super::steps::run_held(tx, task).await?
        || super::access::run_held(tx, task, machine).await?
        || !super::grounds::clear(tx, task, true).await?)
}

pub(crate) async fn claim_queued(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
    only: Option<RunId>,
    availability: Availability<'_>,
) -> Result<Option<Claimed>, StoreError> {
    lock(tx).await?;
    let free = indexes(free_gpus);
    let tool = node_tools::default_of(tools);
    let secs = lease.as_secs_f64();
    let skills = availability.skills;
    let backed_off = availability.backed_off;
    let (candidates, mut placement) = candidates(tx, machine, only, availability).await?;
    for candidate in candidates {
        let run: Uuid = candidate.get(0);
        if backed_off.is_some_and(|set| set.contains(&(machine.0, run))) {
            continue;
        }
        if candidate.get("legacy_wait") {
            run_unjoined(tx, RunId(run), "The original runtime was not recorded before the upgrade. Review the previous work before retrying.").await?;
            continue;
        }
        let task = TaskId(candidate.get(1));
        if held_queued(tx, task, machine).await? {
            continue;
        }
        let selected;
        let (reservation, cards) = if let Some(queue) = &mut placement {
            let Some((size, gpu)) = queue.choose(tx, &candidate, tool).await? else {
                continue;
            };
            // Revalidate only the card whose host share funded this reservation.
            selected = gpu.map(i64::from);
            (Some(json!(size)), selected.as_slice())
        } else {
            (None, free.as_slice())
        };
        let row = tx
            .query_opt(
                claim_sql(),
                &[
                    &machine.0,
                    &tools,
                    &secs,
                    &Some(run),
                    &skills,
                    &cards,
                    &tool,
                    &reservation,
                ],
            )
            .await?;
        if row.is_some() {
            return granted(tx, row, machine).await;
        }
    }
    Ok(None)
}

fn indexes(gpus: &[u32]) -> Vec<i64> {
    gpus.iter().map(|&g| i64::from(g)).collect()
}

async fn granted(
    tx: &Transaction<'_>,
    row: Option<Row>,
    machine: MachineId,
) -> Result<Option<Claimed>, StoreError> {
    let Some(row) = row else { return Ok(None) };
    let (run, task, goal) = (RunId(row.get(0)), TaskId(row.get(2)), GoalId(row.get(5)));
    let write = write_grant::take(tx, task.0, run.0, machine.0).await?;
    browser_profiles::hold(tx, task, run, row.get("claim_generation")).await?;
    let answers = super::answers::task_answers(tx, task).await?;
    emit(tx, Kind::Run, run.0, Some(goal.0)).await?;
    Ok(Some(delivery(row, write, answers)))
}

pub(super) fn delivery(row: Row, write: Option<String>, answers: Vec<RunAnswer>) -> Claimed {
    let (run, task, goal) = (RunId(row.get(0)), TaskId(row.get(2)), GoalId(row.get(5)));
    let mut claimed = Claimed {
        run,
        claim: Claim(row.get(1)),
        claim_generation: row.get("claim_generation"),
        task,
        goal,
        brief: row.get(3),
        task_brief: row.get(14),
        answers,
        tool: row.get(4),
        repo: row.get(6),
        repo_from_core: false,
        base: row.get(7),
        skills: row.get(8),
        secrets: row.get::<_, Json<Vec<secrets::Entry>>>(9).0,
        gpu: row
            .get::<_, Option<i64>>(10)
            .and_then(|g| u32::try_from(g).ok()),
        branch: None,
        branch_pushed: false,
        branch_at: row.get(12),
        branch_start: row.get(15),
        write,
    };
    let n: i32 = row.get(11);
    if claimed.repo.is_some() {
        (claimed.branch, claimed.branch_pushed) =
            (Some(super::branch::name(claimed.task.0, n)), n > 1);
    }
    claimed
}

pub async fn run_renew(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    lease: Duration,
) -> Result<bool, StoreError> {
    super::runtime::renew(tx, None, run, claim, lease).await
}

pub(crate) fn row_kit_pin(row: &Row) -> RunKitPin {
    match row.get::<_, &str>("kit_origin") {
        "private" => RunKitPin::Private {
            kit_id: row.get("private_kit_id"),
            version: row.get("private_kit_version"),
            content_hash: row.get("private_kit_hash"),
        },
        "plugin" => RunKitPin::Plugin,
        _ => RunKitPin::Bundled,
    }
}

fn lapsed(row: &Row) -> Lapsed {
    Lapsed {
        run: RunId(row.get(0)),
        task: TaskId(row.get(1)),
        brief: row.get(2),
        task_brief: row.get("task_brief"),
        tool: row.get(3),
        claim: Claim(row.get(4)),
        kit: row_kit_pin(row),
    }
}

/// The run that replaces a lost one starts from its brief, and its claim gives it every answer of the task: the lost
/// run may have read some, but the new run never saw them (lina#1058).
async fn queue_again(tx: &Transaction<'_>, lost: &Lapsed) -> Result<Option<RunId>, StoreError> {
    let brief = if lost.tool.as_deref() == Some(node_tools::SHELL) {
        super::drive::shell_script(&lost.task_brief, &lost.brief)
    } else {
        &lost.brief
    };
    Ok(
        match queue_attempt_with_kit(
            tx,
            lost.task,
            NewRun {
                brief,
                started_by: StartedBy::Rule,
                tool: lost.tool.as_deref(),
            },
            brief,
            Some(&lost.kit),
        )
        .await?
        {
            Admission::Queued(run) => Some(run),
            Admission::Unchanged(_)
            | Admission::SkillsUnavailable
            | Admission::Awaiting
            | Admission::Held
            | Admission::Blocked(_)
            | Admission::Unavailable => None,
        },
    )
}

pub async fn run_end(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    end: End<'_>,
) -> Result<bool, StoreError> {
    end_with_clock(tx, run, claim, end, None).await
}

pub async fn run_end_at(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    end: End<'_>,
    at: SystemTime,
) -> Result<bool, StoreError> {
    end_with_clock(tx, run, claim, end, Some(at)).await
}

const UPLOADED: &str = "SELECT name FROM goals.artifacts WHERE run_id = $1";

async fn end_with_clock(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    end: End<'_>,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    let cause = redact::stored(end.cause);
    let result = match end.result {
        Some(result) => {
            let files: Vec<String> = query_map(tx, UPLOADED, &[&run.0], |r| r.get(0)).await?;
            Some(run_result::masked(result, &files))
        }
        None => None,
    };
    let end = End {
        cause: &cause,
        result: result.as_deref(),
        ..end
    };
    let is_done = end
        .result
        .and_then(RunResult::parse)
        .is_some_and(|r| r.result == ReportOutcome::Done);
    let mut m = Move::to(&[State::Running], State::Checking)
        .cause(Some(end.cause))
        .claim(claim)
        .at(at)
        .review_window(is_done.then(review_window));
    m.end = Some(&end);
    move_locked(tx, run, m).await
}

/// Returns the stored review deadline for a run, if a done report opened one.
pub async fn review_deadline(
    tx: &Transaction<'_>,
    run: RunId,
) -> Result<Option<SystemTime>, StoreError> {
    query_opt_col::<Option<SystemTime>>(
        tx,
        "SELECT review_deadline FROM goals.runs WHERE run_id = $1",
        &[&run.0],
    )
    .await
    .map(Option::flatten)
}

pub(crate) async fn run_round_limit(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let stopped = Move::to(&[State::Running], State::Cancelled)
        .cause(Some(ROUNDS))
        .claim(claim);
    let Some(Entered { task, .. }) = move_run(tx, run, stopped).await? else {
        return Ok(false);
    };
    let sql = "UPDATE goals.goals g SET limit_reason = 'rounds' FROM goals.tasks t
        WHERE t.task_id = $1 AND g.goal_id = t.goal_id AND g.state = 'open' AND g.limit_reason IS NULL";
    tx.execute(sql, &[&task.0]).await?;
    Ok(true)
}

/// Stops a run that wrote no activity past the stall threshold (crate::goals::stall), under the claim that still holds
/// it: rejected by the core, so the goal driver's follow-up takes it up, and its node finds the claim gone at its next
/// renewal and stops the tool.
pub(super) async fn run_stalled(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    let stopped = Move::to(&[State::Running], State::Rejected)
        .cause(Some(cause))
        .verified_by(Some(CORE))
        .claim(claim);
    move_locked(tx, run, stopped).await
}

/// Ends the run of a hand-back whose node did not find the person's branch on origin at the commit they handed it back
/// at (lina#600): the branch stays theirs, and they hand it back again.
pub async fn run_not_handed(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
) -> Result<bool, StoreError> {
    move_locked(
        tx,
        run,
        Move::to(&[State::Running], State::Cancelled)
            .cause(Some(NOT_HANDED))
            .claim(claim),
    )
    .await
}

pub async fn run_waits(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    until: SystemTime,
    wait: Wait<'_>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (cause, limit) = match wait {
        Wait::Limit => (LIMIT, true),
        Wait::Unstarted(cause) => (cause, false),
    };
    let (floor, total) = (
        LIMIT_WAIT_FLOOR.as_secs_f64(),
        LIMIT_WAIT_TOTAL.as_secs_f64(),
    );
    let Some(goal) = query_opt_col(
        tx,
        WAITS,
        &[&run.0, &claim.0, &until, &cause, &limit, &floor, &total],
    )
    .await?
    else {
        return if limit {
            end_past_limit_total(tx, run, claim, until).await
        } else {
            Ok(false)
        };
    };
    acts::started_to_unknown(tx, run).await?;
    emit(tx, Kind::Run, run.0, Some(goal)).await?;
    Ok(true)
}

pub(super) fn past_limit_total() -> String {
    format!(
        "{LIMIT}: its waits for the limit to reset would pass {} hours in all",
        LIMIT_WAIT_TOTAL.as_secs() / 3600
    )
}

async fn end_past_limit_total(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    until: SystemTime,
) -> Result<bool, StoreError> {
    let floor = LIMIT_WAIT_FLOOR.as_secs_f64();
    if !exec_hit(tx, LIMIT_SPENT, &[&run.0, &claim.0, &until, &floor]).await? {
        return Ok(false);
    }
    let cause = past_limit_total();
    let spent = Move::to(&[State::Running], State::Unverified)
        .cause(Some(cause.as_str()))
        .claim(claim);
    Ok(move_run(tx, run, spent).await?.is_some())
}

pub async fn run_unstarted(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    move_locked(
        tx,
        run,
        Move::to(&[State::Running], State::Unverified)
            .cause(Some(&redact::stored(cause)))
            .claim(claim),
    )
    .await
}

/// Ends a run whose tool is not at its pinned version where the run gets it (lina#2036).
pub(super) async fn run_off_pin(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    let ended = Move {
        keeps_cause: true,
        ..Move::to(&[State::Running], State::Unverified)
    };
    move_locked(tx, run, ended.cause(Some(cause)).claim(claim)).await
}

pub async fn runs_with_skills(tx: &Transaction<'_>) -> Result<Vec<WithSkills>, StoreError> {
    lock(tx).await?;
    query_map(tx, WITH_SKILLS, &[], |row| WithSkills {
        run: RunId(row.get(0)),
        task: TaskId(row.get(1)),
        skills: row.get(2),
        needs: row.get::<_, Json<TaskNeeds>>(3).0,
        tool: row.get(4),
        resumes: row.get(5),
        code: row.get(6),
    })
    .await
}

/// Updates re-joined task needs; emits a task event only when `joined` changed (without touching the goal).
pub async fn task_needs_set(
    tx: &Transaction<'_>,
    task: TaskId,
    needs: &TaskNeeds,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let needs = Json(needs);
    if exec_hit(tx, NEEDS_SET, &[&task.0, &needs]).await? {
        event(tx, Kind::Task, task.0).await?;
    } else {
        exec(tx, VERSION_SET, &[&task.0, &needs]).await?;
    }
    Ok(())
}

pub async fn run_unjoined(
    tx: &Transaction<'_>,
    run: RunId,
    cause: &str,
) -> Result<bool, StoreError> {
    move_locked(
        tx,
        run,
        Move::to(&[State::Queued], State::Unverified).cause(Some(cause)),
    )
    .await
}

pub async fn run_lost(tx: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    let mut m = Move::to(&[State::Running], State::Rejected)
        .cause(Some(LOST))
        .verified_by(Some(CORE));
    m.lapsed = true;
    move_locked(tx, run, m).await
}

/// Ends a run whose act the person refused on its card (lina#572), while it still holds the claim the act was asked
/// under. It is cancelled, so no automatic retry follows, and its cause reaches the goal session's next digest.
pub async fn run_refused(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    let m = Move::to(&[State::Running], State::Cancelled)
        .cause(Some(cause))
        .claim(claim);
    move_locked(tx, run, m).await
}

pub async fn run_cancel(tx: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    run_cancel_at(tx, run, None).await
}

pub async fn run_cancel_at(
    tx: &Transaction<'_>,
    run: RunId,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (target, leaves): (_, &[State]) = match query_opt_col(tx, RECOVERED, &[&run.0]).await? {
        Some(next) => (RunId(next), &[State::Queued, State::Running]),
        None => (run, &[State::Running]),
    };
    let stopped = Move::to(leaves, State::Cancelled)
        .cause(Some(STOPPED_BY_PERSON))
        .at(at);
    Ok(move_run(tx, target, stopped).await?.is_some())
}

/// Exit evidence follows one assignment. It never renews a lease or changes the outcome.
pub(crate) async fn confirm_exit(
    tx: &Transaction<'_>,
    machine: MachineId,
    run: RunId,
    claim_hash: &str,
) -> Result<(), StoreError> {
    confirm_exit_at(tx, machine, run, claim_hash, None).await
}

pub async fn confirm_exit_at(
    tx: &Transaction<'_>,
    machine: MachineId,
    run: RunId,
    claim_hash: &str,
    at: Option<SystemTime>,
) -> Result<(), StoreError> {
    lock(tx).await?;
    if let Some(row) = tx
        .query_opt(
            "UPDATE goals.runs r SET exit_confirmed=true, exit_claim_hash=NULL,
                pause_observed=CASE WHEN r.pause_wanted IS NOT NULL THEN 'stopped' END,
                pause_confirmed_at=CASE WHEN r.pause_wanted IS NOT NULL THEN coalesce($4::timestamptz, now()) END
         FROM goals.tasks t WHERE t.task_id=r.task_id AND r.run_id=$1 AND r.node_id=$2
           AND r.state='cancelled' AND r.exit_confirmed IS FALSE AND r.exit_claim_hash=$3
           AND (r.pause_claim_generation IS NULL OR r.pause_claim_generation = r.claim_generation)
         RETURNING t.goal_id",
            &[&run.0, &machine.0, &claim_hash, &at],
        )
        .await?
    {
        emit(tx, Kind::Run, run.0, Some(row.get(0))).await?;
    } else {
        // An expired lease can reject the end report before cancellation. Keep the
        // receipt on the current offer, which is discarded on release or requeue.
        tx.execute(
            "UPDATE goals.runs SET runtime_offer = runtime_offer || jsonb_build_object('exited', true)
             WHERE run_id=$1 AND node_id=$2 AND state='running' AND start_accepted
               AND runtime_offer->>'tracks_exit' = 'true' AND NOT (runtime_offer ? 'exited')
               AND encode(sha256(uuid_send(claim)), 'hex')=$3",
            &[&run.0, &machine.0, &claim_hash],
        )
        .await?;
    }
    Ok(())
}

pub async fn runs_recover_quiet(
    tx: &Transaction<'_>,
    now: SystemTime,
    hold: Duration,
) -> Result<(), StoreError> {
    recover_with_contacts(tx, now, hold, None).await.map(|_| ())
}

pub(crate) async fn recover_with_contacts(
    tx: &Transaction<'_>,
    now: SystemTime,
    hold: Duration,
    contacts: Option<&nodes::Contacts>,
) -> Result<Vec<MachineId>, StoreError> {
    lock(tx).await?;
    let times = nodes::last_polls(tx, contacts).await?;
    for row in tx
        .query(
            QUIET,
            &[
                &now,
                &hold.as_secs_f64(),
                &times.ids,
                &times.seen,
                &times.reported,
            ],
        )
        .await?
    {
        recover_quiet(tx, &row).await?;
    }
    Ok(times.revoked)
}

pub(crate) async fn runs_recover_revoked(
    tx: &Transaction<'_>,
    node: MachineId,
) -> Result<usize, StoreError> {
    let rows = tx.query(REVOKED, &[&node.0]).await?;
    for row in &rows {
        recover_node_run(tx, row, None).await?;
    }
    Ok(rows.len())
}

async fn recover_quiet(tx: &Transaction<'_>, row: &Row) -> Result<Option<RunId>, StoreError> {
    recover_node_run(tx, row, Some(row.get("quiet_seconds"))).await
}

async fn recover_node_run(
    tx: &Transaction<'_>,
    row: &Row,
    quiet_seconds: Option<i64>,
) -> Result<Option<RunId>, StoreError> {
    let lost = lapsed(row);
    let Some(next) = cancel_and_queue(tx, &lost).await? else {
        return Ok(None);
    };
    let mut data = json!({
        "choice": "requeue", "node_id": row.get::<_, Uuid>("node_id"),
        "task_id": lost.task.0, "run_id": lost.run.0, "next_run_id": next.0,
    });
    let why = if let Some(seconds) = quiet_seconds {
        data["kind"] = json!("node_quiet");
        data["quiet_seconds"] = json!(seconds);
        "The node stopped polling and its lease expired."
    } else {
        data["kind"] = json!("node_revoked");
        "The owner revoked the node's token."
    };
    decision_add(
        tx,
        GoalId(row.get("goal_id")),
        Decision {
            content: Content::Data(&data),
            origin: Origin::Default,
            tier: None,
            todo: None,
            message: None,
            why: Some(why),
            turn: None,
        },
    )
    .await?;
    Ok(Some(next))
}

async fn cancel_and_queue(
    tx: &Transaction<'_>,
    lost: &Lapsed,
) -> Result<Option<RunId>, StoreError> {
    let cancel = Move::to(&[State::Running], State::Cancelled)
        .claim(lost.claim)
        .cause(Some(LOST));
    if move_run(tx, lost.run, cancel).await?.is_none() {
        return Ok(None);
    }
    queue_again(tx, lost).await
}

pub async fn run_cancel_silent(
    tx: &Transaction<'_>,
    run: RunId,
    hold: Duration,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(SILENT, &[&run.0, &hold.as_secs_f64()]).await? else {
        return Ok(false);
    };
    cancel_and_queue(tx, &lapsed(&row)).await?;
    Ok(true)
}

pub async fn run_check(
    tx: &Transaction<'_>,
    run: RunId,
    check: Check<'_>,
) -> Result<bool, StoreError> {
    run_check_opt(tx, run, check, None).await
}

pub async fn run_check_at(
    tx: &Transaction<'_>,
    run: RunId,
    check: Check<'_>,
    at: SystemTime,
) -> Result<bool, StoreError> {
    run_check_opt(tx, run, check, Some(at)).await
}

pub(crate) async fn run_check_opt(
    tx: &Transaction<'_>,
    run: RunId,
    check: Check<'_>,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    // A run waits out its review window with outputs that were compared before, so its input is asked about again under
    // the lock that a correction takes too.
    let outdated = if matches!(check, Check::Proven | Check::ProvenOn(_)) {
        lock(tx).await?;
        super::steps::outdated(tx, run).await?
    } else {
        None
    };
    let check = outdated.as_deref().map_or(check, Check::Rejected);
    let (enters, cause, by, outcome) = match check {
        Check::Proven => (State::Proven, None, Some(CORE), "proven"),
        Check::ProvenOn(c) => (State::Proven, Some(c), Some(CORE), "proven"),
        Check::Rejected(c) => (State::Rejected, Some(c), Some(CORE), "rejected"),
        Check::Unverified(c) => (State::Unverified, Some(c), None, "unverified"),
    };
    // It can name the run's files, whose names the worker chose.
    let cause = cause.map(redact::stored);
    let cause = cause.as_deref();
    if enters == State::Proven {
        let unknown_end = tx
            .query_opt(
                "SELECT 1 FROM goals.end_reports WHERE run_id = $1 AND state = 'unknown'",
                &[&run.0],
            )
            .await?
            .is_some();
        if unknown_end {
            return Ok(false);
        }
        let held_back = tx.query_opt(HELD_BACK, &[&run.0]).await?.is_some();
        let unread = unread_cause(tx, run).await?;
        if !held_back && unread.is_none() {
            let window_open = tx
                .query_opt(
                    "SELECT r.review_deadline IS NOT NULL
                        AND r.review_deadline > coalesce($2::timestamptz, statement_timestamp())
                     FROM goals.runs r
                     WHERE r.run_id = $1 AND r.state = 'checking' AND r.review_objected_at IS NULL",
                    &[&run.0, &at],
                )
                .await?
                .is_some_and(|r| r.get::<_, bool>(0));
            if window_open {
                // Keep the run in `checking` (task still `planned`) until the review deadline passes.
                if let Some(goal) = query_opt_col::<Uuid>(
                    tx,
                    "UPDATE goals.runs r
                     SET verification_outcome = 'proven', verification_reason = $2
                     FROM goals.tasks t
                     WHERE r.run_id = $1 AND r.state = 'checking' AND r.review_objected_at IS NULL
                       AND t.task_id = r.task_id
                       AND (r.verification_outcome IS DISTINCT FROM 'proven'
                            OR r.verification_reason IS DISTINCT FROM $2)
                     RETURNING t.goal_id",
                    &[&run.0, &cause],
                )
                .await?
                {
                    emit(tx, Kind::Run, run.0, Some(goal)).await?;
                }
                return Ok(false);
            }
        }
    }
    finish_run(
        tx,
        run,
        Move::to(&[State::Checking], enters)
            .cause(cause)
            .verified_by(by)
            .at(at)
            .verification(outcome, cause),
    )
    .await
}

pub async fn run_verdict(
    tx: &Transaction<'_>,
    run: RunId,
    by: &AgentId,
    verdict: Verdict,
    note: &str,
) -> Result<bool, StoreError> {
    verdict_opt(tx, run, by, verdict, note, None).await
}

pub async fn run_verdict_at(
    tx: &Transaction<'_>,
    run: RunId,
    by: &AgentId,
    verdict: Verdict,
    note: &str,
    at: SystemTime,
) -> Result<bool, StoreError> {
    verdict_opt(tx, run, by, verdict, note, Some(at)).await
}

async fn verdict_opt(
    tx: &Transaction<'_>,
    run: RunId,
    by: &AgentId,
    verdict: Verdict,
    note: &str,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (enters, outcome) = match verdict {
        Verdict::Accepted => {
            let open = tx
                .query_opt(
                    "SELECT r.review_deadline IS NOT NULL
                        AND r.review_deadline > coalesce($2::timestamptz, statement_timestamp())
                     FROM goals.runs r
                     WHERE r.run_id = $1 AND r.state = 'unverified'",
                    &[&run.0, &at],
                )
                .await?
                .is_some_and(|r| r.get::<_, bool>(0));
            if open {
                return Ok(false);
            }
            (State::Accepted, "accepted")
        }
        Verdict::Rejected => (State::Rejected, "rejected"),
    };
    let m = Move::to(&[State::Unverified], enters)
        .cause(Some(note))
        .verified_by(Some(by.as_str()))
        .at(at)
        .verification(outcome, Some(note));
    finish_run(tx, run, m).await
}

/// Records an objection before the stored review deadline and returns the run to not-done (`rejected`) with the reason.
pub async fn run_object(
    tx: &Transaction<'_>,
    run: RunId,
    by: &str,
    reason: &str,
) -> Result<bool, StoreError> {
    object_opt(tx, run, by, reason, None).await
}

pub async fn run_object_at(
    tx: &Transaction<'_>,
    run: RunId,
    by: &str,
    reason: &str,
    at: SystemTime,
) -> Result<bool, StoreError> {
    object_opt(tx, run, by, reason, Some(at)).await
}

async fn object_opt(
    tx: &Transaction<'_>,
    run: RunId,
    by: &str,
    reason: &str,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    let (by, reason) = (by.trim(), reason.trim());
    if by.is_empty() || reason.is_empty() {
        return Ok(false);
    }
    lock(tx).await?;
    let eligible = tx
        .query_opt(
            "SELECT 1 FROM goals.runs
             WHERE run_id = $1 AND state IN ('checking', 'unverified')
               AND review_deadline IS NOT NULL
               AND coalesce($2::timestamptz, statement_timestamp()) < review_deadline
               AND review_objected_at IS NULL
             FOR UPDATE",
            &[&run.0, &at],
        )
        .await?
        .is_some();
    if !eligible {
        return Ok(false);
    }
    let m = Move::to(&[State::Checking, State::Unverified], State::Rejected)
        .cause(Some(reason))
        .verified_by(Some(by))
        .at(at);
    if move_run(tx, run, m).await?.is_none() {
        return Ok(false);
    }
    exec(
        tx,
        "UPDATE goals.runs
         SET review_objected_at = coalesce($2::timestamptz, now()),
             review_objected_by = $3,
             review_objection = $4
         WHERE run_id = $1",
        &[&run.0, &at, &by, &reason],
    )
    .await?;
    Ok(true)
}

/// Records local resource cleanup status independently of run state and verification outcome.
pub async fn run_cleanup(
    tx: &Transaction<'_>,
    machine: MachineId,
    run: RunId,
    claim_generation: i64,
    outcome: CleanupOutcome<'_>,
) -> Result<bool, StoreError> {
    run_cleanup_opt(tx, machine, run, claim_generation, outcome, None).await
}

pub async fn run_cleanup_at(
    tx: &Transaction<'_>,
    machine: MachineId,
    run: RunId,
    claim_generation: i64,
    outcome: CleanupOutcome<'_>,
    at: SystemTime,
) -> Result<bool, StoreError> {
    run_cleanup_opt(tx, machine, run, claim_generation, outcome, Some(at)).await
}

async fn run_cleanup_opt(
    tx: &Transaction<'_>,
    machine: MachineId,
    run: RunId,
    claim_generation: i64,
    outcome: CleanupOutcome<'_>,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    let (status, error) = match outcome {
        CleanupOutcome::Pending => ("pending", None),
        CleanupOutcome::Ok => ("ok", None),
        CleanupOutcome::Failed(err) => {
            let trimmed = err.trim();
            if trimmed.is_empty() {
                return Ok(false);
            }
            ("failed", Some(trimmed))
        }
    };
    lock(tx).await?;
    let Some(goal) = query_opt_col::<Uuid>(
        tx,
        "UPDATE goals.runs r
         SET cleanup_outcome = $4,
             cleanup_error = $5,
             cleanup_at = coalesce($6::timestamptz, now())
         FROM goals.tasks t
         WHERE r.run_id = $1 AND r.node_id = $2 AND r.claim_generation = $3 AND t.task_id = r.task_id
           AND ($4 <> 'pending' OR r.cleanup_outcome IS DISTINCT FROM 'failed')
           AND (r.cleanup_outcome IS DISTINCT FROM $4 OR r.cleanup_error IS DISTINCT FROM $5)
         RETURNING t.goal_id",
        &[&run.0, &machine.0, &claim_generation, &status, &error, &at],
    )
    .await?
    else {
        return Ok(false);
    };
    // Only a failure is news for the goal. Touching it for other housekeeping would restart its count of no-op wakes.
    emit(tx, Kind::Run, run.0, error.map(|_| goal)).await?;
    Ok(true)
}

/// Leaves `words` for a running run (no event, as lease renewals emit none).
pub async fn run_note(tx: &Transaction<'_>, run: RunId, words: &str) -> Result<Noted, StoreError> {
    leave_note(tx, run, words, Uuid::new_v4()).await
}

pub(crate) async fn leave_note(
    tx: &Transaction<'_>,
    run: RunId,
    words: &str,
    id: Uuid,
) -> Result<Noted, StoreError> {
    lock(tx).await?;
    let Some(tool) = query_opt_col::<Option<String>>(tx, NOTE_RUNNING, &[&run.0]).await? else {
        return Ok(Noted::NotRunning);
    };
    let tool = tool.unwrap_or_default();
    if !node_tools::takes_notes(&tool) {
        return Ok(Noted::NoNotes(tool));
    }
    exec(tx, NOTE_LEAVE, &[&run.0, &words, &id]).await?;
    Ok(Noted::Left)
}

/// The notes due to `runs`, which the poll holds under their claims: the goal session's notes, then each answer of the
/// person the run has not got (lina#1058).
pub async fn run_notes_hand(
    tx: &Transaction<'_>,
    runs: &[Uuid],
) -> Result<Vec<RunNote>, StoreError> {
    lock(tx).await?;
    let mut notes = query_map(tx, NOTE_HAND, &[&runs], |row| RunNote {
        note_id: Some(row.get(2)),
        run: row.get(0),
        words: row.get(1),
        answer: None,
    })
    .await?;
    notes.extend(
        super::answers::hand(tx, runs)
            .await?
            .into_iter()
            .map(|a| RunNote {
                note_id: None,
                run: a.run.0,
                words: super::answers::NOTE_WORDS.to_owned(),
                answer: Some((a.receipt, a.answer)),
            }),
    );
    Ok(notes)
}

/// The node reports that the run took in the notes with these receipts, under the claim it holds (lina#1058).
pub async fn run_read(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    answers: &[Uuid],
) -> Result<(), StoreError> {
    lock(tx).await?;
    super::answers::read(tx, run, claim, answers).await
}

const RUNS_RUNNING: &str = "SELECT node_id, gpu FROM goals.runs WHERE (state = 'running' OR exit_claim_hash IS NOT NULL) AND node_id IS NOT NULL";

/// Allocations still occupied, including cancelled workers awaiting exit.
pub async fn runs_running(tx: &Transaction<'_>) -> Result<Vec<(Uuid, Option<i64>)>, StoreError> {
    query_map(tx, RUNS_RUNNING, &[], |r| (r.get(0), r.get(1))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goals::{branch, verify::code};

    #[test]
    fn the_mask_leaves_every_cause_the_core_reads_by_its_words() {
        let read = [
            LOST,
            LIMIT,
            STALLED,
            ROUNDS,
            goals::recovery::REPEATED_READ,
            STOPPED_BY_PERSON,
            BRANCH_TAKEN,
            NOT_HANDED,
            outward::REFUSED,
            branch::SIGN_IN_REFUSED,
            code::INCOMPLETE_CHECKOUT,
            code::INVALID_PLAYBOOK_PREFIX,
        ];
        let node = [
            "exit",
            "stopped",
            "timeout",
            "authentication",
            "permission denied",
            "executable not found",
        ];
        for cause in read
            .into_iter()
            .chain(node)
            .chain(EXECUTION_FAILURES)
            .chain(goals::kit::steps::REASONS.iter().copied())
        {
            assert_eq!(redact::stored(cause), cause);
        }
    }
}
