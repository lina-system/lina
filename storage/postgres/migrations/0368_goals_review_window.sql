-- Stored review deadline after a done report and separate verification vs cleanup outcomes (lina#1998).
-- goals.goal_stand is rebuilt from 0322_goal_limit_wait.sql so unverified runs with an open review deadline
-- read as waiting until the deadline passes rather than consuming no-progress wakes.
-- Rollback: recreate goals.goal_stand as in 0322_goal_limit_wait.sql, then run
-- ALTER TABLE goals.runs
--     DROP CONSTRAINT runs_cleanup_outcome_coherent,
--     DROP CONSTRAINT runs_review_window_coherent,
--     DROP COLUMN cleanup_at, DROP COLUMN cleanup_error, DROP COLUMN cleanup_outcome,
--     DROP COLUMN verification_reason, DROP COLUMN verification_outcome,
--     DROP COLUMN review_objection, DROP COLUMN review_objected_by, DROP COLUMN review_objected_at,
--     DROP COLUMN review_deadline;
ALTER TABLE goals.runs
    ADD COLUMN review_deadline timestamptz,
    ADD COLUMN review_objected_at timestamptz,
    ADD COLUMN review_objected_by text,
    ADD COLUMN review_objection text,
    ADD COLUMN verification_outcome text
        CHECK (verification_outcome IN ('proven', 'accepted', 'rejected', 'unverified')),
    ADD COLUMN verification_reason text,
    ADD COLUMN cleanup_outcome text
        CHECK (cleanup_outcome IN ('pending', 'ok', 'failed')),
    ADD COLUMN cleanup_error text,
    ADD COLUMN cleanup_at timestamptz,
    ADD CONSTRAINT runs_review_window_coherent CHECK (
        (review_objected_at IS NULL) = (review_objected_by IS NULL)
        AND (review_objected_at IS NULL) = (review_objection IS NULL)
        AND (review_objected_at IS NULL OR review_deadline IS NOT NULL)
        AND (review_objection IS NULL OR btrim(review_objection) <> '')
    ),
    ADD CONSTRAINT runs_cleanup_outcome_coherent CHECK (
        (cleanup_outcome IS NULL) = (cleanup_at IS NULL)
        AND (cleanup_outcome = 'failed') = (cleanup_error IS NOT NULL)
        AND (cleanup_error IS NULL OR btrim(cleanup_error) <> '')
    );

CREATE OR REPLACE VIEW goals.goal_stand WITH (security_invoker = true) AS
WITH ceiling AS (
    SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint
                     FROM public.settings ORDER BY rev DESC LIMIT 1), 5) AS n
), judgements AS (
    SELECT count(*) AS n FROM goals.todos
    WHERE state = 'open' AND judgement AND coalesce(once_key, '') !~ '^decision:[1-9][0-9]*$'
), ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.doer IS NULL AND t.branch_holder = 'run'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM goals.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
                      AND NOT goals.went_ahead(w.todo_id))
      AND NOT EXISTS (SELECT FROM goals.todos h WHERE h.todo_id = ANY(t.held_by) AND h.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE WHEN r.state = 'running' THEN coalesce('run on ' || m.name, 'running') || ': '
                WHEN r.state = 'queued' AND r.limit_until > now()
                    THEN 'usage limit until '
                        || to_char(r.limit_until AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') || ': '
                WHEN r.state = 'queued' THEN 'queued: '
                ELSE 'checks: ' END || t.title AS line,
           CASE r.state WHEN 'running' THEN 'running'
                        WHEN 'queued' THEN 'queued'
                        ELSE 'checks' END AS kind,
           t.title AS task, NULL::text AS todo,
           CASE WHEN r.state = 'running' THEN m.name END AS node,
           NULL::text AS doer,
           CASE WHEN r.state = 'queued' AND r.limit_until > now()
                THEN floor(extract(epoch FROM r.limit_until))::bigint END AS until
    FROM goals.runs r JOIN goals.tasks t USING (task_id) LEFT JOIN public.nodes m USING (node_id)
    WHERE r.state IN ('queued','running','checking')
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           'review until '
               || to_char(r.review_deadline AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
               || ': ' || t.title AS line,
           'checks' AS kind,
           t.title AS task, NULL::text AS todo,
           NULL::text AS node,
           NULL::text AS doer,
           floor(extract(epoch FROM r.review_deadline))::bigint AS until
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'unverified' AND r.review_deadline > now()
    UNION ALL
    SELECT goal_id, n, NULL::timestamptz, 'to start: ' || title,
           'to_start', title, NULL::text, NULL::text, NULL::text, NULL::bigint
    FROM ready
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, t.doer || ': ' || t.title,
           'handed', t.title, NULL::text, NULL::text, t.doer, NULL::bigint
    FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'open'
    WHERE t.state = 'planned'
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, 'the person holds the branch: ' || t.title,
           'owner', t.title, NULL::text, NULL::text, NULL::text, NULL::bigint
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.branch_holder = 'owner'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state IN ('queued','running','checking'))
    UNION ALL
    SELECT goal_id, NULL::int, created_at, what,
           'todo', NULL::text, what, NULL::text, NULL::text, NULL::bigint
    FROM goals.todos
    WHERE state = 'open' AND goal_id IS NOT NULL AND NOT goals.went_ahead(todo_id)
    UNION ALL
    SELECT goal_id, NULL::int, NULL::timestamptz,
           'usage limit until ' || to_char(limit_until AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
           'queued', NULL::text, NULL::text, NULL::text, NULL::text, floor(extract(epoch FROM limit_until))::bigint
    FROM goals.goals
    WHERE state = 'open' AND limit_until > now()
), lines AS (
    SELECT g.goal_id, g.agent, g.state, g.state_why, g.wake_tries, g.wakes, g.changed_at,
           coalesce(g.limit_until > now(), false) AS limited,
           EXISTS (SELECT FROM goals.tasks t WHERE t.goal_id = g.goal_id) AS planned,
           ARRAY(SELECT p.line FROM pending p WHERE p.goal_id = g.goal_id ORDER BY p.n NULLS LAST, p.at) AS pending,
           ARRAY(SELECT 'verify: ' || t.title FROM goals.runs r JOIN goals.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unverified'
                   AND (r.review_deadline IS NULL OR r.review_deadline <= now())
                 ORDER BY t.n) AS verify
    FROM goals.goals g
), moves AS (
    SELECT lines.*,
           NOT limited AND (verify <> '{}' OR pending = '{}') AS agent_moves,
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
                   'node', p.node, 'doer', p.doer, 'until', p.until))
               ORDER BY p.n NULLS LAST, p.at), '[]'::jsonb)
        FROM pending p WHERE p.goal_id = moves.goal_id) AS waits
FROM moves;
