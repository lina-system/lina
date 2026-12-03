-- The work record takes the glossary's names (lina#1471), with no change of behaviour. A schedule is a routine, a
-- run's memo is its run result, the core verifies a run instead of judging it, and a retry from `verify` is started by
-- the goal's agent. work.person_todos had no reader and goes.

ALTER TABLE work.schedules RENAME TO routines;
ALTER TABLE work.routines RENAME COLUMN schedule_id TO routine_id;
ALTER TABLE work.fires RENAME COLUMN schedule_id TO routine_id;
-- The names Postgres gave the key, the checks and the references when 0039 made the tables.
DO $$
DECLARE old text;
BEGIN
    FOR old IN SELECT conname FROM pg_constraint WHERE conrelid = 'work.routines'::regclass AND conname LIKE 'schedules\_%'
    LOOP
        EXECUTE format('ALTER TABLE work.routines RENAME CONSTRAINT %I TO %I', old, 'routines' || substr(old, 10));
    END LOOP;
    FOR old IN SELECT conname FROM pg_constraint WHERE conrelid = 'work.fires'::regclass AND conname LIKE '%schedule\_id%'
    LOOP
        EXECUTE format('ALTER TABLE work.fires RENAME CONSTRAINT %I TO %I', old, replace(old, 'schedule_id', 'routine_id'));
    END LOOP;
END $$;

ALTER TABLE work.runs RENAME COLUMN memo TO result;
ALTER TABLE work.runs RENAME COLUMN judged_by TO verified_by;
ALTER TABLE work.runs DROP CONSTRAINT runs_started_by_check;
UPDATE work.runs SET started_by = 'agent' WHERE started_by = 'owner';
ALTER TABLE work.runs ADD CONSTRAINT runs_started_by_check CHECK (started_by IN ('plan','rule','agent'));

DROP VIEW work.person_todos;

-- As 0087 made it, with the line of an unverified run worded `verify: <task>`.
CREATE OR REPLACE VIEW work.goal_stand WITH (security_invoker = true) AS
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
           ARRAY(SELECT 'verify: ' || t.title FROM work.runs r JOIN work.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unverified' ORDER BY t.n) AS verify
    FROM work.goals g
), moves AS (
    SELECT lines.*, verify <> '{}' OR pending = '{}' AS agent_moves FROM lines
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
            WHEN verify <> '{}' THEN verify
            ELSE ARRAY['decide what is next'] END AS detail,
       changed_at AS since
FROM moves;
