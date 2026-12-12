-- A goal's question that went ahead on its recommendation (0213) holds nothing, so it does not wait on the person (lina#787):
-- `on_person` of goals.items is true for an open, shown to-do only while goals.went_ahead does not hold for it. What
-- waits on the person (the list, its count, the pushes) reads this one column. The to-do itself stays open and its
-- card stays answerable; an answer ends it, and a reopen that replaces the default makes it wait again.
-- Rollback: recreate goals.items with `w.state = 'open' AND w.shown_at IS NOT NULL` as its to-do's on_person, as in
-- 0165_goal_not_started.sql under the names of 0206_domain_schemas.sql.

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
            WHEN EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id) THEN 'running'
            ELSE 'not_started' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM goals.todos w
                       WHERE w.task_id = t.task_id AND w.state = 'open' ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, (SELECT max(r.state_at) FROM goals.runs r WHERE r.task_id = t.task_id),
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = t.task_id)),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id, NULL, g.created_at, t.n,
       '[]'::jsonb
FROM goals.tasks t JOIN goals.goals g USING (goal_id)
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open' AND w.shown_at IS NOT NULL AND NOT goals.went_ahead(w.todo_id),
       w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0,
       '[]'::jsonb
FROM goals.todos w LEFT JOIN goals.goals g USING (goal_id);
