-- A new judgement to-do of a goal turn may wait for a set time (lina#1540). shown_at is when the to-do reached the
-- person, empty while it is held. at_set_time marks one the set-time rule showed, which the day's ceiling counts.
-- The rows that exist reached the person when they were made. A to-do is on the person only once it is shown.
-- Rollback: recreate work.items as in 0109_todo_no_awaited.sql, then drop the two columns.

ALTER TABLE work.todos ADD COLUMN shown_at timestamptz;
ALTER TABLE work.todos ADD COLUMN at_set_time boolean NOT NULL DEFAULT false;
UPDATE work.todos SET shown_at = created_at;

CREATE OR REPLACE VIEW work.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
       CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
FROM work.goals g JOIN work.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open') THEN 'waiting'
            WHEN EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id) THEN 'running'
            ELSE 'not_started' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM work.todos w
                       WHERE w.task_id = t.task_id AND w.state = 'open' ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, (SELECT max(r.state_at) FROM work.runs r WHERE r.task_id = t.task_id),
                (SELECT max(w.state_at) FROM work.todos w WHERE w.task_id = t.task_id)),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id, NULL, g.created_at, t.n,
       '[]'::jsonb
FROM work.tasks t JOIN work.goals g USING (goal_id)
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open' AND w.shown_at IS NOT NULL, w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0,
       '[]'::jsonb
FROM work.todos w LEFT JOIN work.goals g USING (goal_id);
