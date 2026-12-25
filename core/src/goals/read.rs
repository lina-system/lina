//! Read-only views of the goals record; take no lock and emit no event.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use chrono::NaiveDate;

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::activity::run_line;
use super::{GoalId, TaskId, TodoId, branch, query_map, query_opt_col, query_standing};
use crate::goals::run_result::{Outcome, RunResult};
use crate::permissions::{ask::todo::AnswerGate, words};
use crate::store::{AgentId, StoreError, Transaction};

const STAND: &str = "SELECT reading, detail, since FROM goals.goal_stand WHERE goal_id = $1";

/// Shared between the item read and goal digest so card and session agree on `no_node`.
pub(crate) fn no_node() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit = super::run::machine_can_take(
            "able.tools",
            "able.facts",
            "able.os_only",
            "r.tool",
            "t.needs->'joined'",
        );
        let takes = crate::nodes::takes_new_work_sql("able.facts");
        let pin = super::run::pin_allows_claim("r", "t", "able.node_id");
        let write =
            crate::permissions::write_grant::allows_claim_sql("t.task_id", "able.node_id", "r");
        // A profile in use is a wait, which the run's line says; only a node that is not there is "no node".
        let browser = super::browser_profiles::placed_sql("t", "able.node_id", "able.facts");
        format!(
            "r.state = 'queued'
            AND NOT EXISTS (
                SELECT 1 FROM {offers} able
                WHERE coalesce((able.facts->>'slots')::int, 0) > (
                      SELECT count(*) FROM goals.runs taken
                      WHERE taken.node_id = able.node_id AND taken.state = 'running')
                  AND (r.started_runtime IS NOT NULL OR {takes})
                  AND {fit}
                  AND {pin}
                  AND {write}
                  AND {browser})",
            offers = crate::nodes::ACTIVE_OFFERS
        )
    });
    SQL.as_str()
}

/// What a decision's data row records, by kind, read back without ids or reasoning (lina#109, lina#1094); null for a
/// sentence and for an area correction, whose sentence is the line it applied.
macro_rules! decision_data {
    () => {
        "CASE
            WHEN d.data ? 'action' THEN jsonb_strip_nulls(jsonb_build_object(
                'kind', 'vault_write', 'action', d.data -> 'action', 'title', d.data -> 'title',
                'vault', d.data -> 'vault', 'fields', d.data -> 'fields', 'restorable', d.data -> 'restorable'))
            WHEN d.data ? 'secret_grounds' THEN jsonb_build_object(
                'kind', 'secret_grounds', 'n', d.data #> '{secret_grounds,task}',
                'item', d.data #> '{secret_grounds,item}', 'verdict', d.data #> '{secret_grounds,verdict}')
            WHEN d.data ->> 'kind' IN ('node_quiet', 'node_revoked') THEN jsonb_strip_nulls(jsonb_build_object(
                'kind', d.data -> 'kind', 'task', d.data -> 'task_id', 'quiet_seconds', d.data -> 'quiet_seconds'))
        END"
    };
}

/// `goals.goal_stand`, worked out once whatever plan PostgreSQL picks. A plain join lets it work the view out again for
/// each goal, because it expects about one goal behind the row policy. `$where` narrows the goals, and one that only
/// carries a duty's check is left out. The goals are picked in a subquery of their own: only then does PostgreSQL work
/// out no standing for the ones left out.
macro_rules! stands {
    ($where:expr) => {
        concat!(
            "(WITH once AS MATERIALIZED (SELECT * FROM goals.goal_stand WHERE goal_id = ANY (ARRAY(
                SELECT g.goal_id FROM goals.goals g WHERE NOT ",
            $crate::goals::carries_check!("g.goal_id"),
            " AND (",
            $where,
            ")))) SELECT * FROM once)"
        )
    };
}
pub(crate) use stands;

/// The rows of `goals.items`, for reading many of them: its goals through [`stands`], everything else from the view.
/// `$where` narrows the goals whose standing is worked out.
macro_rules! listed_items {
    ($where:expr) => {
        concat!(
            "(SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
                CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END AS detail, s.since, g.line,
                g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
                g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
            FROM goals.goals g JOIN ",
            $crate::goals::stands!($where),
            " s USING (goal_id)
            UNION ALL SELECT * FROM goals.items WHERE kind <> 'goal')"
        )
    };
}
pub(crate) use listed_items;

macro_rules! item_select {
    ($hold:literal, $desk:literal, $contacts:literal, $goals:expr) => {
        concat!(
            "SELECT json_build_object(
            'id', i.item_id, 'kind', i.kind, 'title', i.title, 'state', i.state, 'detail', i.detail,
            'since', floor(extract(epoch FROM i.since))::bigint, 'line', i.line, 'agent', i.agent,
            'doer', i.doer, 'on_person', i.on_person, 'goal_id', i.goal_id, 'task_id', i.task_id,
            'conversation_id', i.conversation_id, 'due', i.due,
            i.kind, CASE i.kind
                WHEN 'goal' THEN (SELECT json_build_object(
                        'purpose', g.purpose, 'area', g.area, 'direction', g.direction,
                        'expected', g.expected,
                        'decisions', coalesce((SELECT json_agg(jsonb_build_object(
                                    'sentence', ", super::drift::history_sentence!(), ", 'data', ", decision_data!(), ", 'origin', d.origin, 'tier', d.tier)
                                || CASE WHEN held.todo_id IS NULL THEN '{}'::jsonb
                                        ELSE jsonb_build_object('held_todo', held.todo_id) END
                                ORDER BY d.decision_id)
                            FROM goals.decisions d
                            LEFT JOIN goals.decisions original ON original.goal_id = d.goal_id
                                AND original.decision_id = (d.data #>> '{area_correction,undo}')::bigint
                            LEFT JOIN goals.todos held ON held.goal_id = d.goal_id AND held.shown_at IS NULL
                                AND held.todo_id = coalesce(d.todo_id, original.todo_id)
                            WHERE d.goal_id = g.goal_id), '[]'),
                        'spend', (SELECT json_build_object(
                            'budget', trim_scale(budget / 1000000)::text,
                            'used', trim_scale(used / 1000000)::text,
                            'reserved', trim_scale(reserved / 1000000)::text,
                            'left', trim_scale((budget - used - reserved) / 1000000)::text,
                            'results', results) FROM goals.goal_spend WHERE goal_id = g.goal_id),
                        -- What the core proved, what the goal's agent accepted and what a linked goal finished are kept
                        -- apart (lina#109, lina#55): a done task is in the list of the one run that finished it, or, with
                        -- no such run, in `delegated` with the linked goal that ended it. A run's pull request is the one
                        -- it submitted; a merge after the end is never read here, so it leaves the finish as it was.
                        -- The person's own end writes no line, so the line it keeps is a working one, not a result.
                        'finish', CASE WHEN g.state = 'done' THEN json_build_object(
                            'proven', coalesce((SELECT json_agg(json_build_object(
                                        'task', t.task_id, 'n', t.n, 'title', t.title, 'done_when', t.done_when,
                                        'pull_request', r.pull_request) ORDER BY t.n)
                                FROM goals.tasks t CROSS JOIN LATERAL (SELECT r.pull_request FROM goals.runs r
                                    WHERE r.task_id = t.task_id AND r.state = 'proven' ORDER BY r.state_at DESC LIMIT 1) r
                                WHERE t.goal_id = g.goal_id AND t.state = 'done'
                                AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id AND newer.needs->>'replaces' = t.n::text)), '[]'),
                            'not_proven', coalesce((SELECT json_agg(json_build_object(
                                        'task', t.task_id, 'n', t.n, 'title', t.title, 'done_when', t.done_when,
                                        'pull_request', r.pull_request) ORDER BY t.n)
                                FROM goals.tasks t CROSS JOIN LATERAL (SELECT r.pull_request FROM goals.runs r
                                    WHERE r.task_id = t.task_id AND r.state = 'accepted' ORDER BY r.state_at DESC LIMIT 1) r
                                WHERE t.goal_id = g.goal_id AND t.state = 'done'
                                AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id AND newer.needs->>'replaces' = t.n::text)), '[]'),
                            'delegated', coalesce((SELECT json_agg(json_build_object(
                                        'task', t.task_id, 'n', t.n, 'title', t.title, 'done_when', t.done_when,
                                        'goal', l.goal_id) ORDER BY t.n)
                                FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'done'
                                WHERE t.goal_id = g.goal_id AND t.state = 'done'
                                AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id AND newer.needs->>'replaces' = t.n::text)), '[]'),
                            'expected', g.expected,
                            'result', CASE WHEN g.state_why = 'person' THEN NULL ELSE g.line END,
                            'decisions', coalesce((SELECT json_agg(json_build_object(
                                        'decision', d.decision_id, 'sentence', ", super::drift::history_sentence!(), ",
                                        'data', ", decision_data!(), ",
                                        'origin', d.origin)
                                    ORDER BY d.decision_id)
                                FROM goals.decisions d WHERE d.goal_id = g.goal_id AND d.origin <> 'person'), '[]')) END,
                        'tasks_verified', CASE WHEN n.planned = 0 THEN NULL ELSE n.verified END,
                        'tasks_planned', CASE WHEN n.planned = 0 THEN NULL ELSE n.planned END,
                        'waits', i.waits, 'follows', g.follows,
                        'followed_by', ARRAY(SELECT f.goal_id FROM goals.goals f
                            WHERE f.follows = g.goal_id ORDER BY f.created_at, f.goal_id),
                        'pause', CASE WHEN g.state = 'stopped' THEN (", super::goal::goal_pause_counts!("g.goal_id"), "
                            SELECT json_build_object(
                                'wanted', 'stopped',
                                'observed', CASE
                                    WHEN pending_runs > 0 THEN 'running'
                                    WHEN untracked_runs > 0 THEN 'unknown'
                                    ELSE 'stopped'
                                END,
                                'done', pending_runs = 0 AND untracked_runs = 0,
                                'pending_runs', pending_runs,
                                'untracked_runs', untracked_runs
                            ) FROM counts) END,
                        GOAL_PROGRESS)
                    FROM goals.goals g
                    CROSS JOIN LATERAL (SELECT count(*) FILTER (WHERE t.state = 'done' AND NOT t.recheck AND EXISTS (
                                SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state = 'proven')) AS verified,
                            count(*) FILTER (WHERE t.state <> 'dropped') AS planned
                        FROM goals.tasks t WHERE t.goal_id = g.goal_id) n
                    WHERE g.goal_id = i.item_id)
                WHEN 'task' THEN (SELECT json_build_object('n', t.n, 'purpose', t.purpose, 'done_when', t.done_when, 'after', t.after,
                    'branch_holder', t.branch_holder, 'repo', t.repo, 'branch_n', t.branch_n, 'branch_start', t.branch_start,
                    'branch_pushing', t.branch_pushing,
                    'waits_for_connection', (SELECT ", super::connection::named_in!("w.once_key"), " FROM goals.todos w
                        WHERE w.todo_id = ANY(t.held_by) AND w.state = 'open' AND starts_with(w.once_key, 'connection:')),
                    'delivery_check', CASE WHEN t.needs -> 'at_delivery' = 'true'::jsonb AND t.needs ? 'delivery_check'
                            AND t.needs #>> '{delivery_check,run_id}' = (
                                SELECT r2.run_id::text FROM goals.runs r2
                                WHERE r2.task_id = t.task_id AND r2.state IN ('proven', 'accepted')
                                ORDER BY r2.state_at DESC, r2.attempt DESC LIMIT 1)
                        THEN json_build_object(
                            'run', t.needs #>> '{delivery_check,run_id}',
                            'status', t.needs #>> '{delivery_check,status}',
                            'last_observation', t.needs #> '{delivery_check,last_observation}',
                            'last_observed_at', t.needs #> '{delivery_check,last_observed_at}',
                            'attempted_at', t.needs #> '{delivery_check,attempted_at}',
                            'reason', t.needs #> '{delivery_check,reason}') END,
                    'forge_issue', (SELECT json_build_object('repo', f.repo, 'number', f.number,
                            'state', CASE t.state WHEN 'planned' THEN 'open' ELSE 'closed' END,
                            'external_ref', f.external_ref, 'milestone', f.milestone, 'labels', f.labels,
                            'relationships', coalesce((SELECT json_agg(json_build_object(
                                        'kind', CASE WHEN o.n::text = t.needs->>'replaces' THEN 'replaces' ELSE 'after' END,
                                        'task', o.task_id, 'repo', other.repo, 'number', other.number) ORDER BY o.n)
                                FROM goals.tasks o JOIN goals.forge_issues other USING (task_id)
                                WHERE o.goal_id = t.goal_id
                                    AND (o.n = ANY(t.after) OR o.n::text = t.needs->>'replaces')), '[]'))
                        FROM goals.forge_issues f WHERE f.task_id = t.task_id),
                    'runs', coalesce((SELECT json_agg(json_build_object(
                                'run', r.run_id, 'attempt', r.attempt, 'state', r.state, 'mid_state', MID_STATE, 'cause', r.cause, 'line', RUN_LINE,
                                'no_node', NO_NODE_PREDICATE, 'result', r.result, 'node', m.name, 'started_runtime', r.started_runtime,
                                'exit_confirmed', r.exit_confirmed,
                                'review_deadline', CASE WHEN r.review_deadline IS NOT NULL
                                    THEN floor(extract(epoch FROM r.review_deadline))::bigint END,
                                'last_report_at', CASE WHEN r.last_report_at IS NOT NULL
                                    THEN floor(extract(epoch FROM r.last_report_at))::bigint END,
                                'review_objection', r.review_objection,
                                'verification_outcome', r.verification_outcome,
                                'cleanup_outcome', r.cleanup_outcome,
                                'cleanup_error', r.cleanup_error,
                                'pause', CASE WHEN r.pause_wanted IS NOT NULL THEN json_build_object(
                                    'wanted', r.pause_wanted,
                                    'observed', r.pause_observed,
                                    'claim_generation', r.pause_claim_generation,
                                    'done', r.pause_observed = 'stopped',
                                    'requested_at', floor(extract(epoch FROM r.pause_requested_at))::bigint,
                                    'confirmed_at', CASE WHEN r.pause_confirmed_at IS NOT NULL
                                        THEN floor(extract(epoch FROM r.pause_confirmed_at))::bigint END
                                ) END,
                                'silent_since', CASE WHEN r.state = 'running' AND r.node_id IS NOT NULL
                                        AND r.lease_until < now() - make_interval(secs => ",
            $hold,
            ")
                                    THEN ", crate::nodes::contact_time!($contacts), " END,
                                'at', floor(extract(epoch FROM r.state_at))::bigint,
                                'limit_until', CASE WHEN r.limit_spent OR (r.state = 'queued' AND r.limit_until > now())
                                    THEN floor(extract(epoch FROM r.limit_until))::bigint END,
                                'pull_request', r.pull_request, 'branch_n', r.branch_n, 'head', r.head,
                                'artifacts', ",
            super::artifact::output_names!($desk),
            ") ORDER BY r.attempt)
                        FROM goals.runs r LEFT JOIN NODE_CONTACTS m USING (node_id)
                        WHERE r.task_id = t.task_id), '[]'))
                    FROM goals.tasks t WHERE t.task_id = i.item_id)
                ELSE (SELECT (jsonb_build_object('options', w.options, 'reason', w.why,
                          'material', w.material, 'answer', w.answer, 'note', w.note,
                          'answered_by', w.ended_by, 'answer_source', w.answer_source, 'opened_by', w.opened_by,
                          'judgement', w.judgement, 'shown', w.shown_at IS NOT NULL,
                          'assignedAgent', w.assigned_agent,
                          'prepared', CASE WHEN w.prepared IS NOT NULL THEN jsonb_build_object(
                              'line', w.prepared -> 'line', 'needs', w.prepared -> 'needs',
                              'by', w.prepared -> 'by', 'at', w.prepared -> 'at',
                              'results', CASE WHEN jsonb_typeof(w.prepared -> 'file') = 'object' THEN coalesce(
                                  (SELECT jsonb_build_object('kind', 'desk', 'repo', a.repo,
                                          'path', t.goal_id::text || '/' || a.name)
                                   FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
                                   WHERE a.run_id = (w.prepared #>> '{file,run}')::uuid
                                       AND a.name = w.prepared #>> '{file,name}' AND a.commit IS NOT NULL),
                                  jsonb_build_object('kind', 'artifact', 'run', w.prepared #> '{file,run}',
                                                     'name', w.prepared #> '{file,name}')) END) END,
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
                               AND NOT starts_with(coalesce(w.once_key, ''), 'connection:')
                               AND (w.goal_id IS NULL OR g.state IN ('done', 'stopped')))))
                          || CASE WHEN w.once_key ~ '^question:[^:]+:clarify:[^:]+$' AND w.approval IS NULL
                                  THEN jsonb_build_object('clarification', true) ELSE '{}'::jsonb END
                          || CASE WHEN w.on_hold_since IS NOT NULL THEN jsonb_build_object('on_hold', true)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.recommend <> '' THEN jsonb_build_object('recommend', w.recommend)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.once_key ~ '^decision:[1-9][0-9]*$'
                                  THEN jsonb_build_object('decision', substr(w.once_key, 10)::bigint)
                                  ELSE '{}'::jsonb END
                          || CASE WHEN starts_with(w.once_key, 'connection:')
                                  THEN jsonb_build_object('connection', ", super::connection::named_in!("w.once_key"), ")
                                  ELSE '{}'::jsonb END
                          || CASE WHEN w.approval IS NOT NULL THEN jsonb_build_object('approval', w.approval)
                                  ELSE '{}'::jsonb END
                          || jsonb_build_object('gate', jsonb_build_object(
                              'approval', ", super::todo::approval!("w."), ",
                              'spending', EXISTS (SELECT FROM goals.spend_cards c WHERE c.todo_id = w.todo_id),
                              'resume', starts_with(coalesce(w.once_key, ''), 'resume:'),
                              'question', CASE WHEN starts_with(w.once_key, 'question:') THEN w.once_key END,
                              'open', w.state = 'open' OR ", super::todo::defaulted!("w."), ",
                              'answerable', NOT (", super::todo::approval!("w."), " AND cardinality(w.options) = 0)
                                  AND NOT starts_with(coalesce(w.once_key, ''), 'connection:'),
                              'reopenable', ", super::todo::reopenable!("w."), "))
                          || jsonb_strip_nulls(jsonb_build_object('once_key', w.import_key,
                                 'external_ref', w.external_ref, 'external_state', w.external_state,
                                 'external_revision', w.external_revision, 'milestone', w.milestone,
                                 'labels', nullif(w.labels, '{}')))
                          || coalesce((SELECT jsonb_build_object('evidence',
                                           jsonb_build_object('kind', e.kind, 'line', e.line))
                                       FROM goals.todo_evidence_shown(w.todo_id) e), '{}'::jsonb)
                          || coalesce((SELECT jsonb_build_object('replies', jsonb_agg(jsonb_build_object(
                                               'source', 'chan:' || r.message, 'sender', r.sender, 'own', r.own,
                                               'at', floor(extract(epoch FROM r.at))::bigint, 'excerpt', r.excerpt)
                                           ORDER BY r.at DESC, r.message DESC))
                                       FROM goals.todo_replies(w.todo_id) r HAVING count(*) > 0), '{}'::jsonb))::json
                      FROM goals.todos w
                      LEFT JOIN goals.goals g ON g.goal_id = w.goal_id
                      WHERE w.todo_id = i.item_id)
            END)
        FROM ",
            listed_items!($goals),
            " i"
        )
    };
}

macro_rules! item_filter {
    () => {
        " WHERE ($1::boolean = false OR i.on_person)
            AND ($2::text IS NULL OR (NOT i.on_person AND coalesce(i.doer, i.agent) = $2::text))
            AND ($3::uuid IS NULL OR i.conversation_id = $3::uuid)
            AND ($4::text IS NULL OR i.kind = $4::text)"
    };
}

/// What the history behind a goal's card reads (lina#59): when the goal was made, the workers of its runs, the line
/// its agent wrote while the goal is under way, and a mark only when something is wrong. Time without news never
/// sets the mark. Whether a due day passed is for the person's own calendar to say, which the transaction does not
/// know: the read keeps the earliest due day of the goal and its open to-dos for [`Item::set_today`]. A worker's
/// `run` and `node_id` are read here only to name it ([`Item::read`]); the kit is the one the task was handed
/// (as in the run's poll package), and the model is the caller's to fill ([`Item::set_models`]).
fn goal_progress() -> String {
    // A task's latest run that the drive takes up again by itself is not stopped: the drive's own query says which.
    let retried = super::drive::FOLLOW_UPS
        .replace("$1", "g.goal_id")
        .replace("$2", &super::drive::LIMITS.follow_ups.to_string())
        .replace("$3", &super::drive::LIMITS.attempts.to_string());
    format!(
        "'since', floor(extract(epoch FROM g.created_at))::bigint,
        'nowLine', CASE WHEN i.state IN ('running', 'waiting', 'stuck') THEN NULLIF(g.line, '') END,
        'workers', (SELECT coalesce(json_agg(json_build_object('kit', w.kit, 'model', NULL::text,
                                                               'node_id', w.node_id, 'run', w.run_id)
                                             ORDER BY w.n, w.attempt), '[]')
            FROM (SELECT t.n, r.attempt, r.node_id, r.run_id, coalesce(t.needs->>'work_kit', g.work_kit, t.kind) AS kit
                  FROM goals.runs r JOIN goals.tasks t USING (task_id)
                  WHERE t.goal_id = g.goal_id AND r.state = 'running'
                  UNION ALL
                  (SELECT t.n, r.attempt, r.node_id, r.run_id, coalesce(t.needs->>'work_kit', g.work_kit, t.kind) AS kit
                   FROM goals.runs r JOIN goals.tasks t USING (task_id)
                   WHERE t.goal_id = g.goal_id
                     AND NOT EXISTS (SELECT FROM goals.runs q JOIN goals.tasks u USING (task_id)
                                     WHERE u.goal_id = g.goal_id AND q.state = 'running')
                   ORDER BY r.state_at DESC, r.attempt DESC LIMIT 1)) w),
        'flag', CASE
            WHEN g.state = 'done' THEN NULL
            WHEN EXISTS (SELECT FROM goals.todos w WHERE w.goal_id = g.goal_id AND w.state = 'open'
                                                      AND w.once_key = 'limit:' || g.goal_id) THEN 'limit'
            WHEN g.state = 'stopped' OR EXISTS (
                SELECT FROM goals.tasks t
                JOIN LATERAL (SELECT r.state FROM goals.runs r WHERE r.task_id = t.task_id
                              ORDER BY r.attempt DESC LIMIT 1) last ON true
                WHERE t.goal_id = g.goal_id AND t.state = 'planned' AND last.state IN ('rejected', 'cancelled')
                  AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
                                  AND NOT goals.went_ahead(w.todo_id))
                  AND t.task_id NOT IN (SELECT f.task_id FROM ({retried}) f)) THEN 'stopped'
            WHEN i.state = 'stuck' THEN 'stuck'
            WHEN EXISTS (
                SELECT FROM goals.tasks t
                JOIN LATERAL (SELECT r.state FROM goals.runs r WHERE r.task_id = t.task_id
                              ORDER BY r.attempt DESC LIMIT 1) last ON true
                WHERE t.goal_id = g.goal_id AND t.state = 'planned' AND last.state = 'unverified') THEN 'check_left'
        END,
        'due_by', CASE WHEN g.state <> 'done' THEN least(g.due, (
            SELECT min(w.due) FROM goals.todos w WHERE w.goal_id = g.goal_id AND w.state = 'open'
                                                 AND NOT goals.went_ahead(w.todo_id))) END"
    )
}

fn filled(sql: &str) -> String {
    sql.replace("NO_NODE_PREDICATE", no_node())
        .replace("RUN_LINE", super::activity::RUN_LINE)
        .replace("MID_STATE", super::stall::MID_STATE)
        .replace("GOAL_PROGRESS", &goal_progress())
        .replace("NODE_CONTACTS", crate::nodes::NODE_CONTACTS)
}

static ITEMS: LazyLock<String> = LazyLock::new(|| {
    filled(concat!(
        item_select!("$5", "$6", "$7", "$2::text IS NULL OR agent = $2"),
        item_filter!(),
        " AND ($3::uuid IS NOT NULL OR i.state NOT IN ('done', 'dropped'))
    ORDER BY NOT i.on_person, coalesce(i.doer, i.agent), i.due NULLS LAST, i.born, i.n, i.item_id"
    ))
});
static FINISHED: LazyLock<String> = LazyLock::new(|| {
    filled(concat!(
        item_select!("$5", "$6", "$8", "$2::text IS NULL OR agent = $2"),
        item_filter!(),
        " AND i.state IN ('done', 'dropped') ORDER BY i.since DESC, i.item_id LIMIT $7"
    ))
});
static BY_ID: LazyLock<String> = LazyLock::new(|| {
    filled(concat!(
        item_select!("$2", "$3", "$4", "goal_id = ANY($1)"),
        " WHERE i.item_id = ANY($1)"
    ))
});
const TOLD: &str = "SELECT keeper, what, once_key, coalesce(answer, ''), approval FROM goals.todos
    WHERE todo_id = $1 AND (once_key IS NOT NULL OR (goal_id IS NULL AND opened_by = 'agent'))";
// The to-do holds its latest answer only. One given before `told_at` is the one that message brought: its turn is made right
// after the answer, and a card answered again got that answer later.
const PERSON_ANSWERS: &str = "SELECT told.todo_id, told.told_at, w.what,
        CASE WHEN w.state = 'done' AND w.ended_by = 'person' AND w.state_at <= told.told_at THEN w.answer END,
        w.answer = ANY (w.options) IS TRUE
    FROM unnest($1::uuid[], $2::timestamptz[]) AS told (todo_id, told_at)
    JOIN goals.todos AS w ON w.todo_id = told.todo_id";
const WENT: &str = "SELECT keeper, what, once_key, coalesce(answer, ''), approval FROM goals.todos WHERE todo_id = $1";
const KEEPER: &str = "SELECT keeper FROM goals.todos WHERE todo_id = $1";
const OPEN_RAISED: &str = "SELECT todo_id FROM goals.todos WHERE state = 'open' AND starts_with(once_key, $1) ORDER BY created_at, todo_id";

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Item {
    row: serde_json::Value,
    /// The run of each of `goal.workers`, in its order; the run id is not shown.
    #[serde(skip)]
    worker_runs: Vec<Uuid>,
    /// The earliest due day of an open goal and of its open to-dos; it is not shown.
    #[serde(skip)]
    due_by: Option<NaiveDate>,
    #[serde(skip)]
    card: Option<Card>,
    /// The once key of a question; it is not shown.
    #[serde(skip)]
    question: Option<String>,
}

/// What decides whether a to-do takes an answer now; it is not shown. An agent's scope hides that a card is a spending
/// one, so a gate is decided on an item read in `Store::shared`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Card {
    pub gate: AnswerGate,
    pub open: bool,
    /// False for an approval without options, which ends only on one of them, and for a wait for a connection, which ends
    /// only with a read. Nobody can answer either.
    pub answerable: bool,
    /// The person ended it and may take that back.
    pub reopenable: bool,
    /// A question whose yes lets one act run.
    names_act: bool,
}

impl Card {
    /// Whose answer may be taken back: reopening a question that names an act also withdraws the yes to it.
    pub(crate) fn reopen_gate(self) -> AnswerGate {
        match self.gate {
            AnswerGate::Anyone if self.names_act => AnswerGate::Act,
            gate => gate,
        }
    }
}

impl Item {
    pub(crate) fn goal_mut(&mut self) -> Option<(String, Uuid, &mut Value)> {
        if self.row["kind"] != "goal" {
            return None;
        }
        let agent = self.row["agent"].as_str().expect("goal agent").to_owned();
        let id = self.row["id"]
            .as_str()
            .expect("goal id")
            .parse()
            .expect("goal UUID");
        Some((agent, id, &mut self.row["goal"]))
    }

    fn endable(&self) -> bool {
        self.row
            .pointer("/todo/endable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// A done goal's `goal.finish`, null for an open goal, a task or a to-do.
    pub(crate) fn finish(&self) -> &Value {
        &self.row["goal"]["finish"]
    }

    pub(super) fn id(&self) -> Uuid {
        uuid_of(&self.row["id"]).expect("item UUID")
    }

    /// The agent whose goal, task or to-do this is.
    pub fn agent(&self) -> Option<AgentId> {
        self.row
            .get("agent")
            .and_then(Value::as_str)
            .map(AgentId::new)
    }

    /// None for a goal or a task.
    pub(crate) fn card(&self) -> Option<Card> {
        self.card
    }

    pub(crate) fn question(&self) -> Option<&str> {
        self.question.as_deref()
    }

    pub(crate) fn set_names_act(&mut self) {
        if let Some(card) = &mut self.card {
            card.names_act = true;
        }
    }

    /// Says which of the to-do's options the device that asks may answer with: all, or none for `refused`.
    pub(crate) fn set_accepts(&mut self, refused: Option<&'static str>) {
        let todo = &mut self.row["todo"];
        let options = match refused {
            Some(_) => serde_json::json!([]),
            None => todo["options"].clone(),
        };
        todo["accepts"] = serde_json::json!({"options": options, "reason": refused});
    }

    /// Says whether the device that asks may open the to-do again.
    pub(crate) fn set_reopen(&mut self, refused: Option<&'static str>) {
        self.row["todo"]["reopen"] =
            serde_json::json!({"allowed": refused.is_none(), "reason": refused});
    }

    /// The runs of the goal's workers, none for a task or a to-do.
    pub fn worker_runs(&self) -> &[Uuid] {
        &self.worker_runs
    }

    /// Gives each worker the model the caller found for its run; a run it found none for keeps null.
    pub fn set_models(&mut self, models: &HashMap<Uuid, String>) {
        let Some(workers) = self
            .row
            .pointer_mut("/goal/workers")
            .and_then(Value::as_array_mut)
        else {
            return;
        };
        for (worker, run) in workers.iter_mut().zip(&self.worker_runs) {
            if let Some(model) = models.get(run) {
                worker["model"] = model.as_str().into();
            }
        }
    }

    /// Marks the goal `overdue` when its earliest due day is before `today`, the person's local date. A mark that
    /// outranks it (a limit, a stop, no change after wakes) stays; one it outranks (a check left) gives way.
    pub fn set_today(&mut self, today: NaiveDate) {
        if self.due_by.is_some_and(|due| due < today)
            && let Some(flag) = self.row.pointer_mut("/goal/flag")
            && (flag.is_null() || *flag == "check_left")
        {
            *flag = "overdue".into();
        }
    }

    /// Whether [`Item::set_today`] needs the person's date for this item.
    pub fn has_due(&self) -> bool {
        self.due_by.is_some()
    }

    fn read(mut row: Value, names: &HashMap<Uuid, String>) -> Self {
        let due_by = row
            .get_mut("goal")
            .and_then(Value::as_object_mut)
            .and_then(|goal| goal.remove("due_by"))
            .and_then(|d| d.as_str().and_then(|d| d.parse().ok()));
        let mut worker_runs = Vec::new();
        for worker in row
            .pointer_mut("/goal/workers")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let Some(worker) = worker.as_object_mut() else {
                continue;
            };
            worker_runs.extend(worker.remove("run").as_ref().and_then(uuid_of));
            let node = worker.remove("node_id").as_ref().and_then(uuid_of);
            worker.insert(
                "node".into(),
                node.and_then(|n| names.get(&n)).cloned().into(),
            );
        }
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok());
        if let (Some(task), Some(id)) = (row.get_mut("task"), id) {
            Self::branches(task, id);
        }
        for run in row
            .pointer_mut("/task/runs")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let mut take = |key| run.as_object_mut().and_then(|run| run.remove(key));
            let (result, cause) = (take("result"), take("cause"));
            run["line"] = run_line(
                run["state"].as_str().expect("run state"),
                run["line"].as_str(),
                cause.as_ref().and_then(Value::as_str),
                result.as_ref().and_then(Value::as_str),
            )
            .into();
        }
        let mut question = None;
        let card = row
            .get_mut("todo")
            .and_then(Value::as_object_mut)
            .and_then(|todo| {
                let gate = todo.remove("gate")?;
                question = gate["question"].as_str().map(str::to_owned);
                Some(Card {
                    gate: AnswerGate::of(
                        gate["spending"] == true,
                        gate["resume"] == true,
                        gate["approval"] == true,
                        todo.get("approval"),
                    ),
                    open: gate["open"] == true,
                    answerable: gate["answerable"] == true,
                    reopenable: gate["reopenable"] == true,
                    names_act: false,
                })
            });
        // An approval to-do carries its words, so every client shows the same line (lina#323).
        if let Some(approval) = row.pointer_mut("/todo/approval")
            && let Some(words) = words::of_approval(approval)
        {
            approval["words"] = serde_json::json!(words);
        }
        Self {
            row,
            worker_runs,
            due_by,
            card,
            question,
        }
    }

    fn node_ids(row: &Value) -> impl Iterator<Item = Uuid> + '_ {
        row.pointer("/goal/workers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| w.get("node_id").and_then(uuid_of))
    }
}

/// What a person reads of a run. A worker's words can claim a success nothing checked, so an unverified run shows them
/// only when its report says it is blocked, which claims none. The raw cause is never shown.
pub(super) fn run_line(
    state: &str,
    line: Option<&str>,
    cause: Option<&str>,
    result: Option<&str>,
) -> Option<String> {
    let blocked = result
        .and_then(RunResult::parse)
        .is_some_and(|r| r.result == Outcome::Blocked);
    if cause == Some(branch::SIGN_IN_REFUSED) {
        Some(run_line!(sign_in).to_owned())
    } else if state == "unverified" && !blocked {
        cause.and_then(super::handoff::proof_line)
    } else {
        RunResult::line(line, result)
    }
}

fn uuid_of(v: &Value) -> Option<Uuid> {
    v.as_str().and_then(|s| Uuid::parse_str(s).ok())
}

/// Reads rows as items, naming each worker's node through the node registry's own code and
/// attaching task deadline bindings with their follow-up reminder states.
async fn read_rows(tx: &Transaction<'_>, mut rows: Vec<Value>) -> Result<Vec<Item>, StoreError> {
    super::access::show(tx, &mut rows).await?;
    let nodes: Vec<Uuid> = rows.iter().flat_map(Item::node_ids).collect();
    let names = if nodes.is_empty() {
        HashMap::new()
    } else {
        crate::nodes::names(tx, &nodes).await?
    };
    let tasks: Vec<TaskId> = rows
        .iter()
        .filter(|r| r.get("kind").and_then(Value::as_str) == Some("task"))
        .filter_map(|r| r.get("id").and_then(uuid_of).map(TaskId))
        .collect();
    let deadlines = super::deadline::read_many(tx, &tasks).await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            if let Some(id) = row.get("id").and_then(uuid_of)
                && let Some(deadline) = deadlines.get(&id)
                && let Some(task) = row.get_mut("task").and_then(Value::as_object_mut)
            {
                task.insert(
                    "deadline".into(),
                    serde_json::to_value(deadline).expect("Deadline serializes"),
                );
            }
            Item::read(row, &names)
        })
        .collect())
}

impl Item {
    /// Each run keeps the branch of the generation it was queued with; `owner_branch` is the person's while they hold
    /// it (lina#600).
    fn branches(task: &mut Value, id: Uuid) {
        let repo = take_str(task, "repo");
        let (start, unconfirmed) = (
            take_str(task, "branch_start"),
            take_str(task, "branch_pushing"),
        );
        let n = take_n(task, "branch_n");
        for run in task
            .get_mut("runs")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let (run_n, head) = (take_n(run, "branch_n"), take_str(run, "head"));
            run["branch"] = branch::of(id, run_n, repo.as_deref(), head.as_deref()).into();
        }
        let held = task.get("branch_holder").and_then(Value::as_str) == Some("owner");
        task["owner_branch"] = held
            .then(|| {
                branch::owner(
                    id,
                    n,
                    repo.as_deref(),
                    start.as_deref(),
                    unconfirmed.as_deref(),
                )
            })
            .into();
    }
}

fn take_n(object: &mut Value, key: &str) -> i32 {
    object
        .as_object_mut()
        .and_then(|o| o.remove(key))
        .and_then(|v| v.as_i64())
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or(1)
}

fn take_str(object: &mut Value, key: &str) -> Option<String> {
    match object.as_object_mut()?.remove(key)? {
        Value::String(s) => Some(s),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Filter<'a> {
    pub on_person: bool,
    pub desk: bool,
    pub agent: Option<&'a AgentId>,
    pub conversation: Option<Uuid>,
    pub kind: Option<&'a str>,
    pub finished: Option<i64>,
    pub hold: Duration,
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
    items_with_contacts(tx, filter, None).await
}

pub(crate) async fn items_with_contacts(
    tx: &Transaction<'_>,
    filter: &Filter<'_>,
    contacts: Option<&Value>,
) -> Result<Vec<Item>, StoreError> {
    let (agent, hold) = (filter.agent.map(AgentId::as_str), filter.hold.as_secs_f64());
    let rows = match filter.finished {
        Some(limit) => {
            query_standing(
                tx,
                FINISHED.as_str(),
                &[
                    &filter.on_person,
                    &agent,
                    &filter.conversation,
                    &filter.kind,
                    &hold,
                    &filter.desk,
                    &limit,
                    &contacts,
                ],
            )
            .await?
        }
        None => {
            query_standing(
                tx,
                ITEMS.as_str(),
                &[
                    &filter.on_person,
                    &agent,
                    &filter.conversation,
                    &filter.kind,
                    &hold,
                    &filter.desk,
                    &contacts,
                ],
            )
            .await?
        }
    };
    read_rows(tx, rows.iter().map(|row| row.get(0)).collect()).await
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
    item_for_board(tx, id, hold, false, None).await
}

pub(crate) async fn item_for_board(
    tx: &Transaction<'_>,
    id: Uuid,
    hold: Duration,
    desk: bool,
    contacts: Option<&Value>,
) -> Result<Option<Item>, StoreError> {
    Ok(items_by_id(tx, &[id], hold, desk, contacts).await?.pop())
}

/// The items with these ids, in no order; an id without an item gives none.
pub(super) async fn items_by_id(
    tx: &Transaction<'_>,
    ids: &[Uuid],
    hold: Duration,
    desk: bool,
    contacts: Option<&Value>,
) -> Result<Vec<Item>, StoreError> {
    let rows = query_standing(
        tx,
        BY_ID.as_str(),
        &[&ids, &hold.as_secs_f64(), &desk, &contacts],
    )
    .await?;
    read_rows(tx, rows.iter().map(|row| row.get(0)).collect()).await
}

pub async fn todo_told(tx: &Transaction<'_>, todo: TodoId) -> Result<Option<Told>, StoreError> {
    told(tx, TOLD, todo).await
}

/// A card's question, which the agent wrote, and what the person answered. No answer for a to-do that is open again or
/// was answered again later, and none for a secret, which the store never holds.
pub(crate) struct CardAnswer {
    pub question: String,
    pub answer: Option<String>,
    /// The answer is one of the card's options.
    pub picked: bool,
}

/// The cards that messages answered, by the to-do each one names and the time it told the answer.
pub(crate) async fn person_answers(
    tx: &Transaction<'_>,
    told: &[(Uuid, SystemTime)],
) -> Result<HashMap<(Uuid, SystemTime), CardAnswer>, StoreError> {
    let (todos, times): (Vec<Uuid>, Vec<SystemTime>) = told.iter().copied().unzip();
    let rows = tx.query(PERSON_ANSWERS, &[&todos, &times]).await?;
    Ok(rows
        .iter()
        .map(|r| {
            let card = CardAnswer {
                question: r.get(2),
                answer: r.get(3),
                picked: r.get(4),
            };
            ((r.get(0), r.get(1)), card)
        })
        .collect())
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

pub async fn goal_belongs(
    tx: &Transaction<'_>,
    goal_id: Uuid,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT FROM goals.goals WHERE goal_id = $1 AND agent = $2)",
            &[&goal_id, &agent.as_str()],
        )
        .await?
        .get(0))
}

pub async fn todo_belongs(
    tx: &Transaction<'_>,
    todo_id: Uuid,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT FROM goals.todos WHERE todo_id = $1 AND (keeper = $2 OR assigned_agent = $2))",
            &[&todo_id, &agent.as_str()],
        )
        .await?
        .get(0))
}

pub async fn question_todo_in(
    tx: &Transaction<'_>,
    todo_id: Uuid,
    conversation: Uuid,
) -> Result<bool, StoreError> {
    let prefix = format!("question:{conversation}:");
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT FROM goals.todos WHERE todo_id = $1 AND starts_with(once_key, $2))",
            &[&todo_id, &prefix],
        )
        .await?
        .get(0))
}

pub async fn decision_belongs(
    tx: &Transaction<'_>,
    decision_id: i64,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT FROM goals.decisions d JOIN goals.goals g USING (goal_id) WHERE d.decision_id = $1 AND g.agent = $2)",
            &[&decision_id, &agent.as_str()],
        )
        .await?
        .get(0))
}

/// Returns whether `agent` currently has any open (non-done, non-stopped) goal.
pub(crate) async fn has_running_goal(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            concat!(
                "SELECT EXISTS (SELECT FROM goals.goals g WHERE agent = $1 AND state NOT IN ('done', 'stopped') AND NOT ",
                super::duty::carries_check!("g.goal_id"),
                ")"
            ),
            &[&agent.as_str()],
        )
        .await?
        .get(0))
}
