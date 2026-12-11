-- A question nobody answers goes ahead with its recommendation at `auto_at`, except at the gate (lina#112): an
-- approval card (`approval` set, or a `question:<conversation>:approval:` key) and a matching of people's accounts
-- (`once_key` 'linking') wait for the person and are never answered by default, so neither carries a time. A
-- judgement is not at the gate: it goes ahead like any other question. 0039 already holds that a time needs a
-- recommendation.
-- A goal's question that went ahead stays open on the person's list, but it no longer holds the goal: goals.went_ahead
-- says so while no later answer or reopen replaced that default, and goal_stand leaves such a to-do out of its waits and
-- out of what keeps a task from starting. The drive's own task queries use the same function.
-- Rollback: recreate goals.goal_stand as in 0208_goal_stand_node.sql; DROP FUNCTION goals.went_ahead(uuid);
--     ALTER TABLE goals.todos DROP CONSTRAINT todos_gated_wait;

ALTER TABLE goals.todos ADD CONSTRAINT todos_gated_wait
    CHECK (auto_at IS NULL
        OR approval IS NULL AND once_key IS DISTINCT FROM 'linking' AND once_key NOT LIKE 'question:%:approval:%');

-- A default row that no later answer replaced, on a to-do that still carries a recommendation: an answer or a reopen
-- writes a person or agent row after it, and a revision that drops the recommendation leaves nothing to go ahead on.
CREATE FUNCTION goals.went_ahead(todo uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT FROM goals.decisions d JOIN goals.todos w USING (todo_id)
        WHERE d.todo_id = todo AND d.origin = 'default' AND w.recommend <> ''
          AND NOT EXISTS (SELECT FROM goals.decisions p
                          WHERE p.todo_id = todo AND p.origin <> 'default' AND p.decision_id > d.decision_id))
$$;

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
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
                      AND NOT goals.went_ahead(w.todo_id))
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
                   'node', p.node, 'doer', p.doer))
               ORDER BY p.n NULLS LAST, p.at), '[]'::jsonb)
        FROM pending p WHERE p.goal_id = moves.goal_id) AS waits
FROM moves;
