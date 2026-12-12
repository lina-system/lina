-- One side holds a code task's branch at a time (lina#600). branch_holder is 'run' while LINA's runs work on it and
-- 'owner' after the person took it over to work on it on their own Mac. Each take-over starts a new branch name:
-- branch_n counts them (the branch is lina/<task id> for 1 and lina/<task id>-<n> after), and a run pushes only to the
-- name of the branch_n it was queued with (goals.runs.branch_n). So a run stopped by the take-over can never write to
-- the branch the person holds, whenever its last push lands. branch_start is the last commit known of the branch the
-- person took: the last one a run reported pushed, or the commit that branch was handed back at. While the person holds
-- it no run is queued for the task, except the one a hand-back queues (started_by 'person') on their branch.
-- handed_head is the commit the person says they handed back at: their branch goes back to the runs ('run') only once
-- that run's node saw the branch on origin at exactly that commit, and stays theirs when it did not.
-- goals.runs.pushing is the commit a run was last let to push: the core cannot read origin, so a push origin took after
-- the node's last report is known only by it. A take-over keeps it as branch_pushing when its run never reported it
-- pushed, and the person's start command starts from it when origin's earlier branch holds it.
-- A goal whose task the person holds waits on them: goal_stand lists that task with the kind 'owner' unless the run
-- of their hand-back is live, and a held task that never ran is not ready to start.
-- Rollback: recreate goals.goal_stand as in 0213_todo_default.sql; put runs_started_by_check back without 'person'
--     once no run has it; ALTER TABLE goals.runs DROP COLUMN branch_n, DROP COLUMN pushing; ALTER TABLE goals.tasks
--     DROP COLUMN branch_holder, DROP COLUMN branch_n, DROP COLUMN branch_start, DROP COLUMN branch_pushing,
--     DROP COLUMN handed_head;

ALTER TABLE goals.tasks ADD COLUMN branch_holder text NOT NULL DEFAULT 'run'
        CHECK (branch_holder IN ('run', 'owner')),
    ADD COLUMN branch_n integer NOT NULL DEFAULT 1 CHECK (branch_n > 0),
    ADD COLUMN branch_start text,
    ADD COLUMN branch_pushing text,
    ADD COLUMN handed_head text,
    ADD CONSTRAINT tasks_owner_holds_code CHECK (branch_holder = 'run' OR repo IS NOT NULL);

ALTER TABLE goals.runs ADD COLUMN branch_n integer NOT NULL DEFAULT 1 CHECK (branch_n > 0), ADD COLUMN pushing text;

ALTER TABLE goals.runs DROP CONSTRAINT runs_started_by_check;
ALTER TABLE goals.runs ADD CONSTRAINT runs_started_by_check CHECK (started_by IN ('plan', 'rule', 'agent', 'person'));

CREATE OR REPLACE VIEW goals.goal_stand WITH (security_invoker = true) AS
WITH ceiling AS (
    SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint
                     FROM public.settings ORDER BY rev DESC LIMIT 1), 5) AS n
), judgements AS (
    SELECT count(*) AS n FROM goals.todos WHERE state = 'open' AND judgement
), ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.doer IS NULL AND t.branch_holder = 'run'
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
    FROM goals.runs r JOIN goals.tasks t USING (task_id) LEFT JOIN public.nodes m USING (node_id)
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
    SELECT t.goal_id, t.n, NULL::timestamptz, 'the person holds the branch: ' || t.title,
           'owner', t.title, NULL::text, NULL::text, NULL::text
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.branch_holder = 'owner'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state IN ('queued','running','checking'))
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
