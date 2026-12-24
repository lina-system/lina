-- Durable multi-step goals (lina#675): what plan a run started from, which files a step is bound to, typed step
-- outputs, and one rule for whether a step may start.
-- A goal is the multi-step run, a goals.tasks row is a step and a goals.runs row is one attempt at it. A saved step is
-- never edited: a task whose needs name another in `replaces` stands for it, and the newest one of that chain is the
-- step's current definition.
-- The functions asked once for each step are PL/pgSQL: it keeps their plans for the session, while an SQL function is
-- planned again at each call and, inlined in goals.goal_stand, makes that view compile for seconds.
-- goals.goal_stand is rebuilt from 0368_goals_review_window.sql: its copy of the readiness rule gives way to
-- goals.step_ready, and a held step is listed with its reason.
-- Existing goals get version 1, the plan as it stands at this migration. A run whose step is still in that plan names
-- it, since that step is unchanged since the run started; a run of a dropped step keeps NULL, its plan was not kept.
-- Rollback: recreate goals.goal_stand as in 0368_goals_review_window.sql, then run
--   DROP FUNCTION goals.step_waited_for(uuid), goals.step_ready(uuid), goals.run_blocks(uuid), goals.step_blocks(uuid, boolean),
--       goals.step_skipped(uuid, boolean), goals.step_unmet(uuid, boolean), goals.step_reads(uuid, integer, boolean),
--       goals.step_source(uuid, integer, boolean), goals.bind_step_inputs(uuid, uuid), goals.step_first_kind(uuid),
--       goals.step_started(uuid), goals.plan_graph(uuid), goals.repo_address(text), goals.step_current(uuid, int),
--       goals.step_lineage(uuid), goals.planned_kind(goals.tasks);
--   DROP TABLE goals.run_inputs, goals.step_inputs, goals.plan_versions;
--   ALTER TABLE goals.runs DROP COLUMN outputs, DROP COLUMN definition_why, DROP COLUMN definition,
--       DROP COLUMN plan_version;

-- The kind the plan named. goals.tasks.kind holds only code and other, and needs.work_kit may come from the goal. A task
-- saved before this migration names none: it is told from what the task holds, so no saved task is written again.
CREATE FUNCTION goals.planned_kind(task goals.tasks) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT coalesce(task.needs ->> 'planned_kind',
        CASE WHEN task.kind = 'code' THEN 'code'
             WHEN 'research-report' = ANY (task.skills) THEN 'research'
             WHEN 'operations-change' = ANY (task.skills) THEN 'operations'
             ELSE 'other' END)
$$;

CREATE TABLE goals.plan_versions (
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    version integer NOT NULL CHECK (version > 0),
    graph jsonb NOT NULL CHECK (jsonb_typeof(graph) = 'array'),
    turn_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (goal_id, version)
);
REVOKE ALL ON goals.plan_versions FROM lina_app;
GRANT SELECT, INSERT ON goals.plan_versions TO lina_app;

ALTER TABLE goals.runs
    ADD COLUMN plan_version integer,
    ADD COLUMN definition text CHECK (definition IN ('saved', 'replacement', 'revised')),
    ADD COLUMN definition_why text,
    ADD COLUMN outputs jsonb CHECK (jsonb_typeof(outputs) = 'object'),
    ADD CONSTRAINT runs_definition_coherent CHECK ((definition IS NULL) = (definition_why IS NULL));

-- The run whose files a waiting step takes for each step it comes after, recorded when that step finishes. A finished
-- run takes no more files, so the run names the revision. source_run is NULL for a part another goal finished.
CREATE TABLE goals.step_inputs (
    task_id uuid NOT NULL REFERENCES goals.tasks (task_id),
    after_n integer NOT NULL,
    source_task uuid NOT NULL REFERENCES goals.tasks (task_id),
    source_run uuid REFERENCES goals.runs (run_id),
    bound_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (task_id, after_n)
);
REVOKE ALL ON goals.step_inputs FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON goals.step_inputs TO lina_app;

-- The files one attempt was given. Never rewritten, so a later attempt on other files leaves this evidence as it was.
CREATE TABLE goals.run_inputs (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    after_n integer NOT NULL,
    source_task uuid NOT NULL REFERENCES goals.tasks (task_id),
    source_run uuid NOT NULL REFERENCES goals.runs (run_id),
    name text NOT NULL,
    sha256 bytea NOT NULL,
    PRIMARY KEY (run_id, after_n, name)
);
REVOKE ALL ON goals.run_inputs FROM lina_app;
GRANT SELECT, INSERT ON goals.run_inputs TO lina_app;

-- The step and every step it replaced, itself first (depth 0). A step replaces only an earlier one, which ends the walk.
CREATE FUNCTION goals.step_lineage(step uuid) RETURNS TABLE (task_id uuid, n integer, depth integer)
LANGUAGE sql STABLE AS $$
    WITH RECURSIVE line AS (
        SELECT t.task_id, t.goal_id, t.n, t.needs, 0 AS depth FROM goals.tasks t WHERE t.task_id = step
        UNION ALL
        SELECT prev.task_id, prev.goal_id, prev.n, prev.needs, line.depth + 1
        FROM line JOIN goals.tasks prev ON prev.goal_id = line.goal_id AND prev.n < line.n
            AND prev.n::text = line.needs ->> 'replaces')
    SELECT line.task_id, line.n, line.depth FROM line
$$;

-- The task that stands for step `step_n` of the goal now: the newest one in its replacement chain.
CREATE FUNCTION goals.step_current(goal uuid, step_n integer) RETURNS uuid LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        WITH RECURSIVE line AS (
            SELECT t.task_id, t.n FROM goals.tasks t WHERE t.goal_id = goal AND t.n = step_n
            UNION ALL
            SELECT newer.task_id, newer.n FROM line CROSS JOIN LATERAL (
                SELECT t.task_id, t.n FROM goals.tasks t
                WHERE t.goal_id = goal AND t.n > line.n AND t.needs ->> 'replaces' = line.n::text
                ORDER BY t.n DESC LIMIT 1) newer)
        SELECT line.task_id FROM line ORDER BY line.n DESC LIMIT 1);
END $$;

-- A repository's address without its sign-in, query and fragment. With no scheme only `user:password@` is a sign-in: the
-- `git@` of `git@host:path` belongs to the address. Git also takes further slashes after `://` and a helper's `name::` before
-- the scheme; after `file:///` comes a path.
CREATE FUNCTION goals.repo_address(repo text) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT regexp_replace(regexp_replace(regexp_replace(repo,
        '^\s*((?:[a-z0-9+.-]+::)*(?!file:///)[a-z][a-z0-9+.-]*://)/*[^/]*@', '\1', 'i'), '^[^/@:]+:[^/]*@', ''), '[?#].*$', '')
$$;

-- The steps of the goal's plan as they are saved. A vault item goes in by name alone.
CREATE FUNCTION goals.plan_graph(goal uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT coalesce(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
        'n', t.n, 'task', t.task_id, 'title', t.title, 'purpose', t.purpose, 'kind', goals.planned_kind(t),
        'after', to_jsonb(t.after), 'replaces', t.needs -> 'replaces', 'review_of', t.needs -> 'review_of',
        'done_when', t.done_when, 'brief_sha256', encode(sha256(convert_to(t.brief, 'UTF8')), 'hex'),
        'tool', t.tool, 'doer', t.doer,
        'repo', goals.repo_address(t.repo),
        'base', t.base, 'skills', to_jsonb(t.skills), 'needs', t.needs -> 'own', 'paths', t.needs -> 'paths',
        'at_delivery', t.needs -> 'at_delivery',
        'secrets', (SELECT coalesce(jsonb_agg(DISTINCT s ->> 'item'), '[]') FROM jsonb_array_elements(t.secrets) s),
        'proof', t.proof, 'outward', t.outward,
        'outputs', t.needs -> 'outputs', 'uses', t.needs -> 'uses', 'order_only', t.needs -> 'order_only',
        'run_when', t.needs -> 'run_when')) ORDER BY t.n), '[]')
    FROM goals.tasks t WHERE t.goal_id = goal AND t.state <> 'dropped'
$$;

-- Whether a run of the goal started from a plan that had this step.
CREATE FUNCTION goals.step_started(step uuid) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT EXISTS (
            SELECT FROM goals.tasks t
            JOIN goals.plan_versions v ON v.goal_id = t.goal_id AND v.graph @> jsonb_build_array(jsonb_build_object('n', t.n))
            JOIN goals.tasks part ON part.goal_id = t.goal_id
            JOIN goals.runs r ON r.task_id = part.task_id AND r.plan_version = v.version
            WHERE t.task_id = step));
END $$;

-- The kind the step had when a run of the goal first started from it, NULL when none did.
CREATE FUNCTION goals.step_first_kind(step uuid) RETURNS text LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT goals.planned_kind(t) FROM goals.step_lineage(step) l JOIN goals.tasks t USING (task_id)
        WHERE goals.step_started(l.task_id) ORDER BY l.n LIMIT 1);
END $$;

-- Binds the goal's waiting steps to the runs that finished the steps they come after. A binding stays as it is, except
-- that naming `step` moves that one step to the current runs, which a retry someone asked for does.
CREATE FUNCTION goals.bind_step_inputs(goal uuid, step uuid DEFAULT NULL) RETURNS void LANGUAGE sql AS $$
    INSERT INTO goals.step_inputs AS bound (task_id, after_n, source_task, source_run)
    SELECT t.task_id, a.n, d.task_id, r.run_id
    FROM goals.tasks t CROSS JOIN LATERAL (SELECT DISTINCT unnest(t.after) AS n) a
    JOIN goals.tasks d ON d.task_id = goals.step_current(t.goal_id, a.n) AND d.state = 'done'
    LEFT JOIN LATERAL (SELECT f.run_id FROM goals.runs f WHERE f.task_id = d.task_id AND f.state IN ('proven', 'accepted')
                       ORDER BY f.attempt DESC LIMIT 1) r ON true
    WHERE t.goal_id = goal AND t.state = 'planned' AND (step IS NULL OR t.task_id = step AND NOT EXISTS (
        SELECT FROM goals.runs live WHERE live.task_id = step
            AND live.state IN ('queued', 'running', 'checking', 'unverified')))
    ON CONFLICT (task_id, after_n) DO UPDATE
        SET source_task = EXCLUDED.source_task, source_run = EXCLUDED.source_run, bound_at = now()
        WHERE step IS NOT NULL AND bound.source_task <> EXCLUDED.source_task
$$;

-- The task whose result the step reads of the step it comes after as `after_n`: the one it is bound to, so its condition
-- and its files come from one version. The current one with `retry`, and once a correction voided the bound one and
-- another replaced it. NULL while that step is not done.
CREATE FUNCTION goals.step_source(step uuid, after_n integer, retry boolean) RETURNS uuid LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT coalesce(bound.task_id, d.task_id) FROM goals.tasks t
        JOIN goals.tasks d ON d.task_id = goals.step_current(t.goal_id, step_source.after_n) AND d.state = 'done'
        LEFT JOIN goals.step_inputs b ON b.task_id = t.task_id AND b.after_n = step_source.after_n AND NOT retry
        LEFT JOIN goals.tasks bound ON bound.task_id = b.source_task AND NOT bound.recheck
        WHERE t.task_id = step);
END $$;

-- The outputs of the result goals.step_source names.
CREATE FUNCTION goals.step_reads(step uuid, after_n integer, retry boolean) RETURNS jsonb LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT f.outputs FROM goals.runs f
        WHERE f.task_id = goals.step_source(step, after_n, retry) AND f.state IN ('proven', 'accepted')
        ORDER BY f.attempt DESC LIMIT 1);
END $$;

-- Why the condition of a step is false, NULL while it holds or the step it reads has not recorded the field.
CREATE FUNCTION goals.step_unmet(step uuid, retry boolean DEFAULT false) RETURNS text LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT format('its condition does not hold: %s of "%s" must be %s and is %s', w.field, d.title, w.equals, r.outputs -> w.field)
        FROM goals.tasks t
        CROSS JOIN LATERAL (SELECT (t.needs #>> '{run_when,task}')::integer AS n, t.needs #>> '{run_when,field}' AS field,
                                   t.needs #> '{run_when,equals}' AS equals) w
        JOIN goals.tasks d ON d.task_id = goals.step_source(step, w.n, retry)
        CROSS JOIN LATERAL (SELECT goals.step_reads(step, w.n, retry) AS outputs) r
        WHERE t.task_id = step AND t.needs ? 'run_when' AND r.outputs ? w.field AND r.outputs -> w.field <> w.equals);
END $$;

-- Why a planned step is skipped, NULL when it is not: its own condition is false, or that of a step it depends on.
-- PROVISIONAL, an open owner choice (docs/design/multi-step-execution.md): a skipped step counts as finished for the
-- goal and the steps after it are skipped too. Everything that asks reads this one function.
CREATE FUNCTION goals.step_skipped(step uuid, retry boolean DEFAULT false) RETURNS text LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        WITH RECURSIVE up AS (
            SELECT t.task_id, t.goal_id, t.n, t.title, t.after FROM goals.tasks t WHERE t.task_id = step AND t.state = 'planned'
            UNION
            SELECT d.task_id, d.goal_id, d.n, d.title, d.after
            FROM up CROSS JOIN LATERAL unnest(up.after) AS a (n)
            JOIN goals.tasks d ON d.goal_id = up.goal_id AND d.task_id = goals.step_current(up.goal_id, a.n) AND d.state = 'planned')
        SELECT CASE WHEN up.task_id = step THEN u.why ELSE format('it depends on "%s", which is skipped: %s', up.title, u.why) END
        FROM up CROSS JOIN LATERAL (SELECT goals.step_unmet(up.task_id, retry AND up.task_id = step) AS why) u
        WHERE u.why IS NOT NULL ORDER BY up.task_id <> step, up.n LIMIT 1);
END $$;

-- Everything that keeps a step from starting because of the plan: itself (`after_n` NULL), then one reason for each
-- step it comes after, and beside it an act of that step nobody has confirmed. A removed step names its own such act
-- too. `retry` says that someone asked for this attempt, so it takes the current inputs.
CREATE FUNCTION goals.step_blocks(step uuid, retry boolean DEFAULT false)
RETURNS TABLE (after_n integer, kind text, why text) LANGUAGE plpgsql STABLE ROWS 2 AS $$
BEGIN
    RETURN QUERY
    WITH t AS (
        SELECT s.*, goals.planned_kind(s) AS planned_kind FROM goals.tasks s WHERE s.task_id = step
    ), source AS (
        SELECT a.n, d.task_id, d.n AS current_n, d.title, d.state, d.state_why, goals.planned_kind(d) AS planned_kind,
               goals.step_first_kind(d.task_id) AS first_kind, b.source_task,
               act.summary AS unknown, again.summary AS again,
               -- A step that declares the verdict of a check, one passing text, and last ended without being proven.
               CASE WHEN d.state = 'planned' AND jsonb_path_exists(d.needs, '$.outputs[*] ? (@.values.size() == 1)') THEN (
                   SELECT CASE WHEN r.state IN ('unverified', 'rejected') THEN r.cause END FROM goals.runs r
                   WHERE r.task_id = d.task_id ORDER BY r.attempt DESC LIMIT 1) END AS unpassed,
               CASE WHEN t.needs #>> '{run_when,task}' = a.n::text THEN t.needs -> 'run_when' END AS run_when,
               CASE WHEN t.needs #>> '{run_when,task}' = a.n::text THEN goals.step_reads(step, a.n, retry) END AS outputs,
               CASE WHEN t.needs #>> '{run_when,task}' = a.n::text THEN (
                   SELECT o.title FROM goals.tasks o WHERE o.task_id = goals.step_source(step, a.n, retry)) END AS read_title
        FROM t CROSS JOIN LATERAL (SELECT DISTINCT unnest(t.after) AS n) a
        LEFT JOIN goals.tasks d ON d.task_id = goals.step_current(t.goal_id, a.n)
        LEFT JOIN goals.step_inputs b ON b.task_id = t.task_id AND b.after_n = a.n
        LEFT JOIN LATERAL (
            SELECT x.summary FROM goals.step_lineage(d.task_id) l JOIN goals.acts x USING (task_id)
            WHERE x.state = 'outcome_unknown' OR x.state = 'started' AND d.state = 'done'
            ORDER BY x.created_at, x.act_id LIMIT 1) act ON true
        -- The person asked for it again and no later attempt did it: the earlier one is still unconfirmed.
        LEFT JOIN LATERAL (
            SELECT x.summary FROM goals.step_lineage(d.task_id) l JOIN goals.acts x USING (task_id)
            WHERE d.state = 'done' AND x.state = 'failed' AND x.outcome_source = 'retry_request'
              AND NOT EXISTS (SELECT FROM goals.step_lineage(d.task_id) k JOIN goals.acts y USING (task_id)
                              WHERE y.key = x.key AND y.state = 'done')
            ORDER BY x.created_at, x.act_id LIMIT 1) again ON true
    )
    SELECT NULL::integer, 'removed', 'it was removed from the plan' || coalesce(': ' || nullif(t.state_why, ''), '')
    FROM t WHERE t.state = 'dropped'
    UNION ALL
    SELECT NULL::integer, 'kind_changed', format('its kind changed from %s to %s after the work had started',
                                                 goals.step_first_kind(step), t.planned_kind)
    FROM t WHERE t.state <> 'dropped' AND goals.step_first_kind(step) <> t.planned_kind
    UNION ALL
    SELECT NULL::integer, 'act_unknown', format('nobody has confirmed whether this took effect: %s', x.summary)
    FROM t CROSS JOIN LATERAL (
        SELECT a.summary FROM goals.step_lineage(step) l JOIN goals.acts a USING (task_id)
        WHERE a.state = 'outcome_unknown' ORDER BY a.created_at, a.act_id LIMIT 1) x
    WHERE t.state = 'dropped'
    UNION ALL
    SELECT NULL::integer, 'skipped', skip.why FROM (SELECT goals.step_skipped(step, retry) AS why) skip WHERE skip.why IS NOT NULL
    UNION ALL
    SELECT s.n, 'act_unknown', format('nobody has confirmed whether this step of "%s" took effect: %s', s.title, s.unknown)
    FROM source s WHERE s.unknown IS NOT NULL
    UNION ALL
    SELECT s.n, held.kind, held.why
    FROM source s CROSS JOIN LATERAL (
        SELECT rule.kind, rule.why FROM (VALUES
            (1, s.task_id IS NULL, 'missing', format('it comes after step %s, which the plan does not have', s.n)),
            (2, s.state = 'dropped', 'removed', format('it comes after "%s", which was removed from the plan%s',
                s.title, coalesce(': ' || nullif(s.state_why, ''), ''))),
            (3, s.first_kind <> s.planned_kind, 'kind_changed',
                format('it comes after "%s", whose kind changed from %s to %s after the work had started',
                       s.title, s.first_kind, s.planned_kind)),
            (4, s.unpassed IS NOT NULL, 'check_failed',
                format('it comes after the check "%s", which has not passed: %s', s.title, s.unpassed)),
            (5, s.state <> 'done', 'after', format('it comes after "%s", which is not done', s.title)),
            (6, s.again IS NOT NULL, 'act_again',
                format('the person asked "%s" to do this again, and it has not been done since: %s', s.title, s.again)),
            (7, s.run_when IS NOT NULL AND NOT coalesce(s.outputs ? (s.run_when ->> 'field'), false), 'output_missing',
                format('its condition cannot be read: "%s" recorded no %s', s.read_title, s.run_when ->> 'field')),
            (8, NOT retry AND s.source_task <> s.task_id
                    AND (SELECT o.recheck FROM goals.tasks o WHERE o.task_id = s.source_task), 'input_outdated',
                format('its recorded input from step %s no longer counts, since the target or method was corrected; a retry takes the one from step %s',
                       (SELECT o.n FROM goals.tasks o WHERE o.task_id = s.source_task), s.current_n))
        ) AS rule (rank, holds, kind, why) WHERE rule.holds ORDER BY rule.rank LIMIT 1) held;
END $$;

-- What stands now against giving out a run of the step that is already queued: what the plan says, and as `person` an
-- open to-do the step waits on and a vault item the person's words do not allow, by the last verdict. The run keeps the
-- inputs it was queued with, so a replacement still on its way, a later output and a corrected input do not hold it.
CREATE FUNCTION goals.run_blocks(step uuid) RETURNS TABLE (after_n integer, kind text, why text)
LANGUAGE sql STABLE AS $$
    SELECT b.after_n, b.kind, b.why FROM goals.step_blocks(step) b
    WHERE b.kind IN ('removed', 'kind_changed', 'act_unknown', 'act_again')
    UNION ALL
    SELECT NULL, 'person', format('it waits for the answer to "%s"', w.what)
    FROM goals.tasks t JOIN goals.todos w ON w.todo_id = ANY (t.held_by) WHERE t.task_id = step AND w.state = 'open'
    UNION ALL
    SELECT NULL, 'person', format('the vault item "%s" is %s', v.item, v.grounds ->> 'why')
    FROM (SELECT DISTINCT ON (s ->> 'item') s ->> 'item' AS item, d.data -> 'secret_grounds' AS grounds
          FROM goals.tasks t CROSS JOIN LATERAL jsonb_array_elements(t.secrets) s
          JOIN goals.decisions d ON d.goal_id = t.goal_id AND d.data #>> '{secret_grounds,task}' = t.n::text
              AND d.data #>> '{secret_grounds,item}' = s ->> 'item'
          WHERE t.task_id = step ORDER BY s ->> 'item', d.decision_id DESC) v
    WHERE v.grounds ->> 'verdict' = 'held'
$$;

-- Whether the step starts now: planned, for a run to do, never run, nothing asked about it and nothing in the plan
-- against it. The driver, the goal's reading and the to-do hold rule all ask this one function.
CREATE FUNCTION goals.step_ready(step uuid) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN (
        SELECT EXISTS (
            SELECT FROM goals.tasks t
            WHERE t.task_id = step AND t.state = 'planned' AND t.doer IS NULL AND t.branch_holder = 'run'
              AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id)
              AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = t.task_id AND w.state = 'open'
                              AND NOT goals.went_ahead(w.todo_id))
              AND NOT EXISTS (SELECT FROM goals.todos h WHERE h.todo_id = ANY (t.held_by) AND h.state = 'open')
              AND NOT EXISTS (SELECT FROM goals.step_blocks(t.task_id))));
END $$;

-- Whether a planned step that is not skipped comes after this one, or after a step that replaced it.
CREATE FUNCTION goals.step_waited_for(step uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT FROM goals.tasks s JOIN goals.tasks t ON t.goal_id = s.goal_id AND t.state = 'planned'
        CROSS JOIN LATERAL unnest(t.after) AS a (n)
        CROSS JOIN LATERAL goals.step_lineage(goals.step_current(t.goal_id, a.n)) l
        WHERE s.task_id = step AND l.task_id = step AND goals.step_skipped(t.task_id) IS NULL)
$$;

INSERT INTO goals.plan_versions (goal_id, version, graph)
SELECT g.goal_id, 1, goals.plan_graph(g.goal_id) FROM goals.goals g
WHERE EXISTS (SELECT FROM goals.tasks t WHERE t.goal_id = g.goal_id);
UPDATE goals.runs r SET plan_version = 1 FROM goals.tasks t WHERE t.task_id = r.task_id AND t.state <> 'dropped';
SELECT goals.bind_step_inputs(g.goal_id) FROM goals.goals g WHERE g.state <> 'done';
-- A run already given out or waiting for a node keeps the files it was to be given: those of the very steps its task
-- names, whatever replaces one of them now.
INSERT INTO goals.run_inputs (run_id, after_n, source_task, source_run, name, sha256)
SELECT r.run_id, d.n, d.task_id, f.run_id, a.name, a.sha256
FROM goals.runs r JOIN goals.tasks t USING (task_id)
JOIN goals.tasks d ON d.goal_id = t.goal_id AND d.n = ANY (t.after)
CROSS JOIN LATERAL (SELECT s.run_id FROM goals.runs s WHERE s.task_id = d.task_id AND s.state IN ('proven', 'accepted')
                    ORDER BY s.attempt DESC LIMIT 1) f
JOIN goals.artifacts a ON a.run_id = f.run_id
WHERE r.state IN ('queued', 'running');

CREATE OR REPLACE VIEW goals.goal_stand WITH (security_invoker = true) AS
WITH ceiling AS (
    SELECT coalesce((SELECT (settings #>> '{todos,ceiling}')::bigint
                     FROM public.settings ORDER BY rev DESC LIMIT 1), 5) AS n
), judgements AS (
    SELECT count(*) AS n FROM goals.todos
    WHERE state = 'open' AND judgement AND coalesce(once_key, '') !~ '^decision:[1-9][0-9]*$'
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
                THEN floor(extract(epoch FROM r.limit_until))::bigint END AS until,
           NULL::text AS why, false AS for_agent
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
           floor(extract(epoch FROM r.review_deadline))::bigint AS until,
           NULL::text, false
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'unverified' AND r.review_deadline > now()
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, 'to start: ' || t.title,
           'to_start', t.title, NULL::text, NULL::text, NULL::text, NULL::bigint, NULL::text, false
    FROM goals.tasks t WHERE t.state = 'planned' AND goals.step_ready(t.task_id)
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, t.doer || ': ' || t.title,
           'handed', t.title, NULL::text, NULL::text, t.doer, NULL::bigint, NULL::text, false
    FROM goals.tasks t JOIN goals.goals l ON l.task_id = t.task_id AND l.state = 'open'
    WHERE t.state = 'planned'
    UNION ALL
    SELECT t.goal_id, t.n, NULL::timestamptz, 'the person holds the branch: ' || t.title,
           'owner', t.title, NULL::text, NULL::text, NULL::text, NULL::bigint, NULL::text, false
    FROM goals.tasks t
    WHERE t.state = 'planned' AND t.branch_holder = 'owner'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id AND r.state IN ('queued','running','checking'))
    UNION ALL
    SELECT goal_id, NULL::int, created_at, what,
           'todo', NULL::text, what, NULL::text, NULL::text, NULL::bigint, NULL::text, false
    FROM goals.todos
    WHERE state = 'open' AND goal_id IS NOT NULL AND NOT goals.went_ahead(todo_id)
    UNION ALL
    SELECT goal_id, NULL::int, NULL::timestamptz,
           'usage limit until ' || to_char(limit_until AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
           'queued', NULL::text, NULL::text, NULL::text, NULL::text, floor(extract(epoch FROM limit_until))::bigint,
           NULL::text, false
    FROM goals.goals
    WHERE state = 'open' AND limit_until > now()
), lines AS (
    SELECT g.goal_id, g.agent, g.state, g.state_why, g.wake_tries, g.wakes, g.changed_at,
           coalesce(g.limit_until > now(), false) AS limited,
           EXISTS (SELECT FROM goals.tasks t WHERE t.goal_id = g.goal_id) AS planned,
           w.pending, w.held, w.waits,
           ARRAY(SELECT 'verify: ' || t.title FROM goals.runs r JOIN goals.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unverified'
                   AND (r.review_deadline IS NULL OR r.review_deadline <= now())
                 ORDER BY t.n) AS verify
    -- For each goal by itself, so that reading one goal asks about the steps of no other.
    FROM goals.goals g CROSS JOIN LATERAL (
        WITH held AS (
            -- A planned step the plan keeps from starting, or whose queued run is not given out, and a removed one that
            -- work had started with and nothing replaced or the person withdrew. The goal's session moves on from each,
            -- except where only the person or a receipt can tell; the goal itself never waits for a removed one. A
            -- skipped step stays listed on a finished goal, which it did not keep open.
            SELECT t.n, t.title,
                   coalesce(max(b.why) FILTER (WHERE b.kind = 'skipped'),
                            string_agg(b.why, '; ' ORDER BY b.after_n NULLS FIRST, b.kind DESC)) AS why,
                   CASE WHEN bool_or(b.kind = 'skipped') THEN 'skipped' ELSE 'held' END AS kind,
                   t.state = 'dropped' OR bool_or(b.kind = 'skipped') OR NOT bool_or(b.kind IN ('act_unknown', 'person')) AS for_agent,
                   t.state = 'dropped' AS removed
            FROM goals.tasks t
            LEFT JOIN LATERAL (SELECT r.state FROM goals.runs r WHERE r.task_id = t.task_id
                AND r.state IN ('queued', 'running', 'checking', 'unverified')) live ON true
            CROSS JOIN LATERAL (
                SELECT * FROM goals.step_blocks(t.task_id) WHERE t.state = 'dropped' OR live.state IS NULL
                UNION ALL
                SELECT * FROM goals.run_blocks(t.task_id) WHERE t.state = 'planned' AND live.state = 'queued') b
            WHERE t.goal_id = g.goal_id
              AND (g.state = 'open' AND t.state IN ('planned', 'dropped') OR g.state = 'done' AND t.state = 'planned')
              AND b.kind <> 'after' AND (g.state = 'open' OR b.kind = 'skipped')
              AND (t.state = 'planned' AND t.doer IS NULL
                   OR t.state = 'dropped' AND b.after_n IS NULL AND goals.step_started(t.task_id)
                       AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id
                                       AND newer.needs ->> 'replaces' = t.n::text)
                       AND NOT EXISTS (SELECT FROM goals.goal_requests q WHERE q.goal_id = t.goal_id AND q.task_id = t.task_id
                                       AND q.status = 'withdrawn' AND q.end_by = 'person'))
            GROUP BY t.task_id, t.n, t.title
        ), waits AS (
            SELECT p.n, p.at, p.line, p.kind, p.task, p.todo, p.node, p.doer, p.until, p.why, p.for_agent FROM pending p
            WHERE p.goal_id = g.goal_id AND NOT (p.kind = 'queued' AND p.n IS NOT NULL AND EXISTS (SELECT FROM held h WHERE h.n = p.n))
            UNION ALL
            -- The goal waits for no removed step, so the card names it in `waits` and the reading's detail does not.
            SELECT h.n, NULL, CASE WHEN NOT h.removed THEN h.kind || ': ' || h.title || ': ' || h.why END,
                   h.kind, h.title, NULL, NULL, NULL, NULL, h.why, h.for_agent
            FROM held h
        )
        SELECT coalesce(array_agg(p.line ORDER BY p.n NULLS LAST, p.at) FILTER (WHERE NOT p.for_agent), '{}') AS pending,
               coalesce(array_agg(p.line ORDER BY p.n) FILTER (WHERE p.for_agent AND p.line IS NOT NULL), '{}') AS held,
               coalesce(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                       'kind', p.kind, 'task', p.task, 'todo', p.todo,
                       'node', p.node, 'doer', p.doer, 'until', p.until, 'why', p.why))
                   ORDER BY p.n NULLS LAST, p.at), '[]') AS waits
        FROM waits p) w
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
            WHEN NOT agent_moves THEN pending || held
            WHEN NOT planned THEN ARRAY['plan']
            WHEN verify <> '{}' THEN verify || held
            ELSE ARRAY['decide what is next'] || held END AS detail,
       changed_at AS since,
       waits
FROM moves;
