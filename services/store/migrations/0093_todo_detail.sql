-- An open to-do's detail was ARRAY[awaited]. awaited is NOT NULL and defaults to 'person', so a client
-- that shows detail printed that internal word (lina#1567). An open to-do's detail is empty. A goal's
-- detail and a task's detail stay as 0087 left them, including one line per open to-do that names a task.
CREATE OR REPLACE VIEW work.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state, s.detail, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n
FROM work.goals g JOIN work.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open') THEN 'waiting'
            WHEN EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id) THEN 'running'
            ELSE 'not_started' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.awaited || ': ' || w.what FROM work.todos w
                       WHERE w.task_id = t.task_id AND w.state = 'open' ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, (SELECT max(r.state_at) FROM work.runs r WHERE r.task_id = t.task_id),
                (SELECT max(w.state_at) FROM work.todos w WHERE w.task_id = t.task_id)),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id, NULL, g.created_at, t.n
FROM work.tasks t JOIN work.goals g USING (goal_id)
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open', w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0
FROM work.todos w LEFT JOIN work.goals g USING (goal_id);

GRANT SELECT ON work.items TO lina_app;
