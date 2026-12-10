-- The waits of a goal name the node a run is on as `node`, as the client API does (lina#618). The view is otherwise as
-- migration 0165 wrote it, under the names migrations 0206 and 0207 gave its tables and columns.
CREATE OR REPLACE VIEW goals.goal_stand WITH (security_invoker = true) AS
WITH ceiling AS (
    SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint
                     FROM public.settings ORDER BY rev DESC LIMIT 1), 5) AS n
), judgements AS (
    SELECT count(*) AS n FROM goals.todos WHERE state = 'open' AND judgement
), ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.doer IS NULL
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM goals.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE r.state WHEN 'running' THEN coalesce('run on ' || m.name, 'running') || ': '
                        WHEN 'queued' THEN 'queued: '
                        ELSE 'checks: ' END || t.title AS line,
           CASE r.state WHEN 'running' THEN 'running'
                        WHEN 'queued' THEN 'queued'
                        ELSE 'checks' END AS kind,
           t.title AS task, NULL::text AS todo,
           CASE WHEN r.state = 'running' THEN m.name END AS node,
           NULL::text AS doer
    FROM goals.runs r JOIN goals.tasks t USING (task_id) LEFT JOIN goals.nodes m USING (node_id)
    WHERE r.state IN ('queued','running','checking')
    UNION ALL
    SELECT goal_id, n, NULL::timestamptz, 'to start: ' || title,
           'to_start', title, NULL::text, NULL::text, NULL::text
    FROM ready
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, t.doer || ': ' || t.title,
           'handed', t.title, NULL::text, NULL::text, t.doer
    FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'open'
    WHERE t.state = 'planned'
    UNION ALL
    SELECT goal_id, NULL::int, created_at, what,
           'todo', NULL::text, what, NULL::text, NULL::text
    FROM goals.todos
    WHERE state = 'open' AND goal_id IS NOT NULL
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
                   'node', p.node, 'doer', p.doer))
               ORDER BY p.n NULLS LAST, p.at), '[]'::jsonb)
        FROM pending p WHERE p.goal_id = moves.goal_id) AS waits
FROM moves;
