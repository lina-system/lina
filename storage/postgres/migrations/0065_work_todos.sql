-- What the person has to do is a to-do in the record, the views and the events, and there is no reviewer (lina#1441).
-- The table, its column, indexes and constraint take the new name, and work.items names its rows 'todo'. A check
-- that proves a run now makes its task done, so no run is ever 'reviewing': a run left in that state goes to the
-- goal's agent as 'unverified', the one name for a run that waits for a verdict. A goal names its agent in the column
-- `agent`. Today's singular tables (work.wait, work.todo, ...) are not touched.
ALTER TABLE work.waits RENAME TO todos;
ALTER TABLE work.todos RENAME COLUMN wait_id TO todo_id;
ALTER TABLE work.todos RENAME CONSTRAINT waits_recommend_is_an_option TO todos_recommend_is_an_option;
ALTER INDEX work.waits_once RENAME TO todos_once;
ALTER INDEX work.waits_open RENAME TO todos_open;
-- The names Postgres gave the key, the checks and the references when 0039 made the table.
DO $$
DECLARE old text;
BEGIN
    FOR old IN SELECT conname FROM pg_constraint WHERE conrelid = 'work.todos'::regclass AND conname LIKE 'waits\_%'
    LOOP
        EXECUTE format('ALTER TABLE work.todos RENAME CONSTRAINT %I TO %I', old, replace('todos' || substr(old, 6), 'wait_id', 'todo_id'));
    END LOOP;
END $$;

-- work.items reads work.goal_stand, so it goes first.
DROP VIEW work.items;
DROP VIEW work.goal_stand;
DROP VIEW work.person_waits;
DROP VIEW work.agents;

ALTER TABLE work.goals RENAME COLUMN owner TO agent;
DO $$
DECLARE old text;
BEGIN
    FOR old IN SELECT conname FROM pg_constraint WHERE conrelid = 'work.goals'::regclass AND conname LIKE 'goals\_owner\_%'
    LOOP
        EXECUTE format('ALTER TABLE work.goals RENAME CONSTRAINT %I TO %I', old, replace(old, 'goals_owner_', 'goals_agent_'));
    END LOOP;
END $$;

DROP INDEX work.runs_one_live;
ALTER TABLE work.runs DROP CONSTRAINT runs_state_check;
UPDATE work.runs SET state = 'unverified', state_at = now() WHERE state = 'reviewing';
-- A new name only, so the time of the state stays.
UPDATE work.runs SET state = 'unverified' WHERE state = 'unjudged';
ALTER TABLE work.runs ADD CONSTRAINT runs_state_check CHECK (state IN
    ('queued','running','checking','unverified','proven','accepted','rejected','cancelled'));
-- One live run for each task: the store refuses a second one.
CREATE UNIQUE INDEX runs_one_live ON work.runs (task_id)
    WHERE state IN ('queued','running','checking','unverified');

ALTER TABLE work.tasks DROP COLUMN reviewer;
ALTER TABLE memory.agents DROP COLUMN reviewer;

-- The reading of a goal (W6). Its agent has the move when a run is unverified or nothing is pending; pending are the
-- runs on their way (queued, running, checking), the tasks ready to start and the open to-dos. A task is ready when it
-- is planned, never had a run, every task in its `after` list is done and no open to-do names it. `detail` is what the
-- agent has to do when it has the move, else one line for each pending thing.
CREATE VIEW work.goal_stand WITH (security_invoker = true) AS
WITH ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM work.tasks t
    WHERE t.state = 'planned'
      AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM work.todos w WHERE w.task_id = t.task_id AND w.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE r.state WHEN 'running' THEN 'run on ' || m.name || ': '
                        WHEN 'queued' THEN 'queued: '
                        ELSE 'checks: ' END || t.title AS line
    FROM work.runs r JOIN work.tasks t USING (task_id) LEFT JOIN work.machines m USING (machine_id)
    WHERE r.state IN ('queued','running','checking')
    UNION ALL
    SELECT goal_id, n, NULL, 'to start: ' || title FROM ready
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

-- The person's to-dos: every open one, listed by the character that keeps it.
CREATE VIEW work.person_todos WITH (security_invoker = true) AS
SELECT todo_id, keeper, what, why, recommend, material, awaited, goal_id, task_id, created_at
FROM work.todos
WHERE state = 'open'
ORDER BY keeper, created_at;

-- Every view reads these rows: one for each goal, task and to-do.
-- A task's state follows its runs and the to-dos that name it, so its time is the latest change of any of the three.
-- While it waits, its detail is one line for each open to-do that names it, worded as work.goal_stand words one.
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

-- The agents the core serves, for the app's home. memory.agents forces row-level security, so a work read, which sets
-- no agent, would see no row of it. This view runs with the rights of the role that ran migrate, as
-- memory.recover_turns() does (0036): that role must be a superuser or have BYPASSRLS, as the store's own superuser
-- does, or the view shows no agent and raises no error. It shows the three facts the contract returns and nothing else
-- of a row.
CREATE VIEW work.agents AS
SELECT agent_id AS id, coalesce(nullif(display_name, ''), agent_id) AS name, specialty
FROM memory.agents WHERE model IS NOT NULL AND deleted_at IS NULL;

GRANT SELECT ON work.goal_stand, work.person_todos, work.items, work.agents TO lina_app;
