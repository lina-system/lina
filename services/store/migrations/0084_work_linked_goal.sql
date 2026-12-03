-- One agent hands a part of its goal to another as a linked goal (lina#1321). The part is a task of the first goal
-- whose doer is the other agent, which never gets a run, and the linked goal is the doer's own goal, which names the
-- task it carries in `task_id`: one goal for each handed task. So the other agent works in a conversation of kind
-- 'goal' like any goal, and work.parts with the conversation kind 'part', which nothing wrote, go.
ALTER TABLE work.goals ADD COLUMN task_id uuid UNIQUE REFERENCES work.tasks (task_id);

DROP TABLE work.parts;
ALTER TABLE memory.conversations
    DROP CONSTRAINT conversations_kind_check,
    ADD CONSTRAINT conversations_kind_check CHECK (kind IN ('app','goal'));

-- work.items reads work.goal_stand, so it goes first. Only work.goal_stand changes: work.items is as 0065 made it.
-- Besides the handed tasks, the pending line of a running run with no machine changes: the plain subagent's run has
-- none, which made its line NULL, and a reading with a NULL line failed in the core and ended its goals' driver.
DROP VIEW work.items;
DROP VIEW work.goal_stand;

-- The reading of a goal (W6). Its agent has the move when a run is unverified or nothing is pending; pending are the
-- runs on their way (queued, running, checking), the tasks ready to start, the open to-dos and the planned handed
-- tasks whose linked goal is open. A task is ready when it is planned, has no doer, never had a run, every task in its
-- `after` list is done and no open to-do names it. A handed task is pending while the doer's goal is open, so the first
-- goal waits for it as it waits for a run, and a linked goal that stops gives the first goal's agent the move.
-- `detail` is what the agent has to do when it has the move, else one line for each pending thing.
CREATE VIEW work.goal_stand WITH (security_invoker = true) AS
WITH ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM work.tasks t
    WHERE t.state = 'planned' AND t.doer IS NULL
      AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE r.state WHEN 'running' THEN coalesce('run on ' || m.name, 'running') || ': '
                        WHEN 'queued' THEN 'queued: '
                        ELSE 'checks: ' END || t.title AS line
    FROM work.runs r JOIN work.tasks t USING (task_id) LEFT JOIN work.machines m USING (machine_id)
    WHERE r.state IN ('queued','running','checking')
    UNION ALL
    SELECT goal_id, n, NULL, 'to start: ' || title FROM ready
    UNION ALL
    SELECT t.goal_id, t.n, NULL, t.doer || ': ' || t.title
    FROM work.tasks t JOIN work.goals l ON l.task_id = t.task_id AND l.state = 'open'
    WHERE t.state = 'planned'
    UNION ALL
    SELECT goal_id, NULL, created_at, awaited || ': ' || what FROM work.todos
    WHERE state = 'open' AND goal_id IS NOT NULL
), lines AS (
    SELECT g.goal_id, g.agent, g.state, g.state_why, g.wake_tries, g.changed_at,
           EXISTS (SELECT FROM work.tasks t WHERE t.goal_id = g.goal_id) AS planned,
           ARRAY(SELECT p.line FROM pending p WHERE p.goal_id = g.goal_id ORDER BY p.n NULLS LAST, p.at) AS pending,
           ARRAY(SELECT 'judge: ' || t.title FROM work.runs r JOIN work.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unverified' ORDER BY t.n) AS judge
    FROM work.goals g
), moves AS (
    SELECT lines.*, judge <> '{}' OR pending = '{}' AS agent_moves FROM lines
)
SELECT goal_id, agent,
       CASE WHEN state IN ('done','stopped') THEN state
            WHEN agent_moves AND wake_tries >= 3 THEN 'stuck'
            WHEN agent_moves THEN 'running'
            ELSE 'waiting' END AS reading,
       CASE WHEN state = 'done' THEN '{}'
            WHEN state = 'stopped' THEN ARRAY[state_why]
            WHEN NOT agent_moves THEN pending
            WHEN NOT planned THEN ARRAY['plan']
            WHEN judge <> '{}' THEN judge
            ELSE ARRAY['decide what is next'] END AS detail,
       changed_at AS since
FROM moves;

CREATE VIEW work.items WITH (security_invoker = true) AS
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
       CASE w.state WHEN 'open' THEN ARRAY[w.awaited] ELSE '{}' END, w.state_at, w.line,
       w.keeper, NULL, w.state = 'open', w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0
FROM work.todos w LEFT JOIN work.goals g USING (goal_id);

GRANT SELECT ON work.goal_stand, work.items TO lina_app;
