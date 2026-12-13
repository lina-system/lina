-- A decision the goal session records on the person's ground (tier 3: money, people outside, what a backup cannot
-- undo, what a thing is) opens a judgement to-do on the person, and the tasks added in the same plan call wait for
-- every such to-do of theirs to be answered (lina#572). goals.tasks.held_by names those to-dos; a task holds none
-- unless such a call added it. goals.goal_stand is rebuilt from 0252_run_limit_wait.sql and goals.items from
-- 0235_task_run_state.sql with only that wait added: a held task is not ready, and it reads waiting on the to-dos.
-- Rollback: recreate goals.goal_stand as in 0252_run_limit_wait.sql and goals.items as in 0235_task_run_state.sql,
-- then drop goals.tasks.held_by.

ALTER TABLE goals.tasks ADD COLUMN held_by uuid[] NOT NULL DEFAULT '{}';

CREATE OR REPLACE VIEW goals.goal_stand WITH (security_invoker = true) AS
WITH ceiling AS (
    SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint
                     FROM public.settings ORDER BY rev DESC LIMIT 1), 5) AS n
), judgements AS (
    SELECT count(*) AS n FROM goals.todos
    WHERE state = 'open' AND judgement AND coalesce(once_key, '') !~ '^decision:[1-9][0-9]*$'
), ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.doer IS NULL AND t.branch_holder = 'run'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM goals.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
                      AND NOT goals.went_ahead(w.todo_id))
      AND NOT EXISTS (SELECT FROM goals.todos h WHERE h.todo_id = ANY(t.held_by) AND h.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE WHEN r.state = 'running' THEN coalesce('run on ' || m.name, 'running') || ': '
                WHEN r.state = 'queued' AND r.limit_until > now()
                    THEN 'usage limit until '
                        || to_char(r.limit_until AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') || ': '
                WHEN r.state = 'queued' THEN 'queued: '
                ELSE 'checks: ' END || t.title AS line,
           CASE r.state WHEN 'running' THEN 'running'
                        WHEN 'queued' THEN 'queued'
                        ELSE 'checks' END AS kind,
           t.title AS task, NULL::text AS todo,
           CASE WHEN r.state = 'running' THEN m.name END AS node,
           NULL::text AS doer,
           CASE WHEN r.state = 'queued' AND r.limit_until > now()
                THEN floor(extract(epoch FROM r.limit_until))::bigint END AS until
    FROM goals.runs r JOIN goals.tasks t USING (task_id) LEFT JOIN public.nodes m USING (node_id)
    WHERE r.state IN ('queued','running','checking')
    UNION ALL
    SELECT goal_id, n, NULL::timestamptz, 'to start: ' || title,
           'to_start', title, NULL::text, NULL::text, NULL::text, NULL::bigint
    FROM ready
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, t.doer || ': ' || t.title,
           'handed', t.title, NULL::text, NULL::text, t.doer, NULL::bigint
    FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'open'
    WHERE t.state = 'planned'
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, 'the person holds the branch: ' || t.title,
           'owner', t.title, NULL::text, NULL::text, NULL::text, NULL::bigint
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.branch_holder = 'owner'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state IN ('queued','running','checking'))
    UNION ALL
    SELECT goal_id, NULL::int, created_at, what,
           'todo', NULL::text, what, NULL::text, NULL::text, NULL::bigint
    FROM goals.todos
    WHERE state = 'open' AND goal_id IS NOT NULL AND NOT goals.went_ahead(todo_id)
), lines AS (
    SELECT g.goal_id, g.agent, g.state, g.state_why, g.wake_tries, g.wakes, g.changed_at,
           EXISTS (SELECT FROM goals.tasks t WHERE t.goal_id = g.goal_id) AS planned,
           ARRAY(SELECT p.line FROM pending p WHERE p.goal_id = g.goal_id ORDER BY p.n NULLS LAST, p.at) AS pending,
           ARRAY(SELECT 'verify: ' || t.title FROM goals.runs r JOIN goals.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unverified' ORDER BY t.n) AS verify
    FROM goals.goals g
), moves AS (
    SELECT lines.*,
           verify <> '{}' OR pending = '{}' AS agent_moves,
           (SELECT n FROM judgements) >= (SELECT n FROM ceiling) AS at_ceiling
    FROM lines
)
SELECT goal_id, agent,
       CASE WHEN state IN ('done','stopped') THEN state
            WHEN NOT planned AND wakes = 0 AND at_ceiling THEN 'not_started'
            WHEN agent_moves AND wake_tries >= 3 THEN 'stuck'
            WHEN agent_moves THEN 'running'
            ELSE 'waiting' END AS reading,
       CASE WHEN state = 'done' THEN '{}'
            WHEN state = 'stopped' THEN ARRAY[state_why]
            WHEN NOT planned AND wakes = 0 AND at_ceiling THEN ARRAY['judgement to-dos are at the ceiling']
            WHEN NOT agent_moves THEN pending
            WHEN NOT planned THEN ARRAY['plan']
            WHEN verify <> '{}' THEN verify
            ELSE ARRAY['decide what is next'] END AS detail,
       changed_at AS since,
       (SELECT coalesce(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                   'kind', p.kind, 'task', p.task, 'todo', p.todo,
                   'node', p.node, 'doer', p.doer, 'until', p.until))
               ORDER BY p.n NULLS LAST, p.at), '[]'::jsonb)
        FROM pending p WHERE p.goal_id = moves.goal_id) AS waits
FROM moves;

CREATE OR REPLACE VIEW goals.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
       CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
FROM goals.goals g JOIN goals.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM goals.todos w WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))
                         AND w.state = 'open') THEN 'waiting'
            WHEN runs.since IS NULL THEN 'not_started'
            WHEN g.state = 'stopped' THEN 'stopped'
            WHEN runs.active THEN 'running'
            ELSE 'waiting' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM goals.todos w
                       WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by)) AND w.state = 'open'
                       ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, runs.since, CASE WHEN t.state = 'planned' AND runs.since IS NOT NULL THEN g.state_at END,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id, NULL, g.created_at, t.n,
       '[]'::jsonb
FROM goals.tasks t JOIN goals.goals g USING (goal_id)
CROSS JOIN LATERAL (
    SELECT max(r.state_at) AS since, bool_or(r.state IN ('queued','running','checking')) AS active
    FROM goals.runs r WHERE r.task_id = t.task_id
) runs
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open' AND w.shown_at IS NOT NULL AND NOT goals.went_ahead(w.todo_id),
       w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0,
       '[]'::jsonb
FROM goals.todos w LEFT JOIN goals.goals g USING (goal_id);
