-- A past attempt stays in the record after a stop. Only work still in progress can keep a task running.
-- Rollback: restore goals.items from 0223_went_ahead_not_waiting.sql.

CREATE OR REPLACE VIEW goals.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
       CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
FROM goals.goals g JOIN goals.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open') THEN 'waiting'
            WHEN runs.since IS NULL THEN 'not_started'
            WHEN g.state = 'stopped' THEN 'stopped'
            WHEN runs.active THEN 'running'
            ELSE 'waiting' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM goals.todos w
                       WHERE w.task_id = t.task_id AND w.state = 'open' ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, runs.since, CASE WHEN t.state = 'planned' AND runs.since IS NOT NULL THEN g.state_at END,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = t.task_id)),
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
