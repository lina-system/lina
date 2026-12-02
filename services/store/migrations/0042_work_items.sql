-- The item read of the work view (lina#1365, design on lina#1099). A goal, a task and a wait on the person are each
-- one item, and every view of the app is a filter over the one view work.items, so two views cannot disagree. The
-- record gains the one line an agent writes for an item's state, a due date on goals and waits, and the options a
-- wait offers. Nothing writes line or options yet; their record functions come with lina#1367.
ALTER TABLE work.goals ADD COLUMN line text NOT NULL DEFAULT '', ADD COLUMN due date;
ALTER TABLE work.tasks ADD COLUMN line text NOT NULL DEFAULT '';
ALTER TABLE work.waits
    ADD COLUMN line text NOT NULL DEFAULT '',
    ADD COLUMN due date,
    ADD COLUMN options text[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT waits_recommend_is_an_option
        CHECK (options = '{}' OR recommend = '' OR recommend = ANY (options));

-- Every view reads these rows: one for each goal, task and wait.
-- A task's state follows its runs and the waits that name it, so its time is the latest change of any of the three.
-- While it waits, its detail is one line for each open wait that names it, worded as work.goal_stand words a wait.
CREATE VIEW work.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state, s.detail, s.since, g.line,
       g.owner, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n
FROM work.goals g JOIN work.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM work.waits w WHERE w.task_id = t.task_id AND w.state = 'open') THEN 'waiting'
            WHEN EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id) THEN 'running'
            ELSE 'not_started' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.awaited || ': ' || w.what FROM work.waits w
                       WHERE w.task_id = t.task_id AND w.state = 'open' ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, (SELECT max(r.state_at) FROM work.runs r WHERE r.task_id = t.task_id),
                (SELECT max(w.state_at) FROM work.waits w WHERE w.task_id = t.task_id)),
       t.line,
       g.owner, t.doer, false, t.goal_id, NULL, g.conversation_id, NULL, g.created_at, t.n
FROM work.tasks t JOIN work.goals g USING (goal_id)
UNION ALL
SELECT w.wait_id, 'wait', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       CASE w.state WHEN 'open' THEN ARRAY[w.awaited] ELSE '{}' END, w.state_at, w.line,
       w.keeper, NULL, w.state = 'open', w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0
FROM work.waits w LEFT JOIN work.goals g USING (goal_id);
GRANT SELECT ON work.items TO lina_app;

-- The agents the core serves, for the app's home. memory.agents forces row-level security, so a work read, which sets
-- no agent, would see no row of it. This view runs with the rights of the role that ran migrate, as
-- memory.recover_turns() does (0036): that role must be a superuser or have BYPASSRLS, as the store's own superuser
-- does, or the view shows no agent and raises no error. It shows the four facts the contract returns and nothing else
-- of a row.
CREATE VIEW work.agents AS
SELECT agent_id AS id, coalesce(nullif(display_name, ''), agent_id) AS name, specialty, reviewer
FROM memory.agents WHERE model IS NOT NULL AND deleted_at IS NULL;
GRANT SELECT ON work.agents TO lina_app;
