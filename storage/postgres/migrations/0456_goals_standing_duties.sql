-- Standing duties (lina#2115, design lina#2114): the record of work that never finishes, each check of it, each
-- incident a check found, and one receipt for every time an incident's goal ended.
-- An incident is one row for a duty, target, kind and sequence number, and it names its goal in a required column, so
-- it can never hold a second goal. A duty has at most one running check.
-- A check that runs as a shell run on a node is carried by a goal no list shows: goals.items and memory.search leave
-- such goals out, and memory.search their decisions too.
-- No existing row is changed.
-- Rollback: recreate goals.items as in 0371_goals_task_deadlines.sql and memory.search as in
--   0411_open_and_search.sql, then
--   DROP TABLE goals.duty_receipts, goals.duty_checks, goals.duty_incidents, goals.duties;

CREATE TABLE goals.duties (
    duty_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent text NOT NULL CHECK (btrim(agent) <> ''),
    title text NOT NULL CHECK (btrim(title) <> ''),
    target text NOT NULL CHECK (btrim(target) <> ''),
    criteria text NOT NULL CHECK (btrim(criteria) <> ''),
    actions text[] NOT NULL DEFAULT '{}',     -- the scope of the goals it opens; grants nothing
    check_file text,                          -- a trusted pre-check in the core's folder
    check_script text,                        -- or a model-free shell run on a node
    check_needs jsonb,                        -- what that node must offer
    cron text NOT NULL,
    zone text NOT NULL,
    until timestamptz,                        -- the duty ends by itself at this time
    next_due timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'paused', 'ended')),
    state_why text NOT NULL DEFAULT '',
    state_at timestamptz NOT NULL,
    last_good_at timestamptz,                 -- the last check that read the state, whatever it found
    last_good_evidence text,
    failure_streak integer NOT NULL DEFAULT 0 CHECK (failure_streak >= 0),
    incident_seq integer NOT NULL DEFAULT 1 CHECK (incident_seq >= 1),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    created_at timestamptz NOT NULL,
    CHECK (num_nonnulls(check_file, check_script) = 1),
    CHECK ((check_script IS NULL) = (check_needs IS NULL)),
    CHECK ((last_good_at IS NULL) = (last_good_evidence IS NULL))
);

CREATE INDEX duties_due_idx ON goals.duties (next_due) WHERE state = 'active';

CREATE TABLE goals.duty_incidents (
    incident_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    duty_id uuid NOT NULL REFERENCES goals.duties (duty_id),
    target text NOT NULL,
    kind text NOT NULL CHECK (btrim(kind) <> ''),
    seq integer NOT NULL CHECK (seq >= 1),
    goal_id uuid NOT NULL UNIQUE REFERENCES goals.goals (goal_id),
    opened_at timestamptz NOT NULL,
    recovered_at timestamptz,                 -- a later ok check, never the end of the goal
    UNIQUE (duty_id, target, kind, seq)
);

CREATE TABLE goals.duty_checks (
    check_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    duty_id uuid NOT NULL REFERENCES goals.duties (duty_id),
    revision bigint NOT NULL,                 -- the duty's revision the check read
    due timestamptz NOT NULL,
    started_at timestamptz NOT NULL,
    deadline timestamptz NOT NULL,
    goal_id uuid UNIQUE REFERENCES goals.goals (goal_id),  -- carries a shell run; shown in no list
    result text CHECK (result IN ('ok', 'violation', 'unknown', 'dropped')),
    evidence text,                            -- what the check read, or why its result is unknown
    incident_id uuid REFERENCES goals.duty_incidents (incident_id),
    ended_at timestamptz,
    CHECK ((result IS NULL) = (ended_at IS NULL)),
    CHECK ((result IS NOT DISTINCT FROM 'violation') = (incident_id IS NOT NULL)),
    CHECK (result IS NULL OR result = 'dropped' OR evidence IS NOT NULL)
);

CREATE UNIQUE INDEX duty_checks_one_running ON goals.duty_checks (duty_id) WHERE result IS NULL;
CREATE INDEX duty_checks_duty_idx ON goals.duty_checks (duty_id, ended_at DESC);
CREATE INDEX duty_checks_incident_idx ON goals.duty_checks (incident_id) WHERE incident_id IS NOT NULL;

CREATE TABLE goals.duty_receipts (
    receipt_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    incident_id uuid NOT NULL REFERENCES goals.duty_incidents (incident_id),
    ended text NOT NULL CHECK (ended IN ('done', 'stopped', 'person')),
    why text NOT NULL DEFAULT '',
    line text CHECK (btrim(line) <> ''),      -- NULL: the goal ended without one, so its result is unknown
    at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX duty_receipts_incident_idx ON goals.duty_receipts (incident_id, receipt_id DESC);

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['duties', 'duty_incidents', 'duty_checks', 'duty_receipts'] LOOP
        EXECUTE format('ALTER TABLE goals.%I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE goals.%I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY lina_work_all ON goals.%I USING (true) WITH CHECK (true)', t);
        EXECUTE format('CREATE POLICY lina_owner_holder_select ON goals.%I AS RESTRICTIVE FOR SELECT
            USING (''owner'' = ANY (public.lina_current_holders()))', t);
        EXECUTE format('CREATE POLICY lina_owner_holder_insert ON goals.%I AS RESTRICTIVE FOR INSERT
            WITH CHECK (public.lina_current_person() = ''owner'')', t);
        EXECUTE format('CREATE POLICY lina_owner_holder_update ON goals.%I AS RESTRICTIVE FOR UPDATE
            USING (public.lina_current_person() = ''owner'')
            WITH CHECK (public.lina_current_person() = ''owner'')', t);
        EXECUTE format('CREATE POLICY lina_owner_holder_delete ON goals.%I AS RESTRICTIVE FOR DELETE
            USING (public.lina_current_person() = ''owner'')', t);
        EXECUTE format('REVOKE ALL ON goals.%I FROM PUBLIC, lina_app', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE ON goals.duties, goals.duty_incidents, goals.duty_checks TO lina_app;
GRANT SELECT, INSERT ON goals.duty_receipts TO lina_app;

CREATE OR REPLACE VIEW goals.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
       CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
FROM goals.goals g JOIN goals.goal_stand s USING (goal_id)
WHERE NOT EXISTS (SELECT FROM goals.duty_checks c WHERE c.goal_id = g.goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM goals.todos w WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))
                         AND w.state = 'open') THEN 'waiting'
            WHEN runs.since IS NULL THEN 'not_started'
            WHEN g.state = 'stopped' THEN 'stopped'
            WHEN runs.active THEN 'running'
            ELSE 'waiting' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM goals.todos w
                       WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by)) AND w.state = 'open'
                       ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, runs.since, CASE WHEN t.state = 'planned' AND runs.since IS NOT NULL THEN g.state_at END,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id,
       coalesce(d.due_date, (d.due_at AT TIME ZONE d.zone)::date),
       g.created_at, t.n,
       '[]'::jsonb
FROM goals.tasks t JOIN goals.goals g USING (goal_id)
LEFT JOIN goals.task_deadlines d ON d.task_id = t.task_id
CROSS JOIN LATERAL (
    SELECT max(r.state_at) AS since, bool_or(r.state IN ('queued','running','checking')) AS active
    FROM goals.runs r WHERE r.task_id = t.task_id
) runs
WHERE NOT EXISTS (SELECT FROM goals.duty_checks c WHERE c.goal_id = t.goal_id)
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open' AND w.shown_at IS NOT NULL AND NOT goals.went_ahead(w.todo_id),
       w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0,
       '[]'::jsonb
FROM goals.todos w LEFT JOIN goals.goals g USING (goal_id);

-- 0411's search with one more condition: the goal that carries a duty's check is no hit.
CREATE OR REPLACE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), holders AS (
        SELECT public.lina_current_holders() AS list
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM talk.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM talk.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM memory.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND s.holder = ANY (holders.list)
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM memory.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent())
                         AND l.holder = ANY (holders.list)
                         AND l.state IN ('current', 'contested')
                         AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s
                                             JOIN talk.messages AS m USING (message_id)
                                         WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM memory.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND p.holder = ANY (holders.list)
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM goals.goals AS g
                     WHERE 'owner' = ANY (holders.list)
                         AND NOT EXISTS (SELECT FROM goals.duty_checks AS c WHERE c.goal_id = g.goal_id)
                         AND strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM goals.todos AS t
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                             nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM goals.decisions AS d
                     WHERE 'owner' = ANY (holders.list)
                         AND NOT EXISTS (SELECT FROM goals.duty_checks AS c WHERE c.goal_id = d.goal_id)
                         AND strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN talk.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
        UNION ALL
        -- Midnight UTC, whatever the session's time zone: the tool prints the date in UTC.
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, lined.terms,
            l.line_id
        FROM lined JOIN memory.lines AS l USING (line_id)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, paged.terms,
            p.page_id
        FROM paged JOIN memory.pages AS p USING (slug)
        UNION ALL
        SELECT 'goal:' || g.goal_id, 'goal', g.changed_at, 'agent',
            concat_ws(' ', g.title, g.direction, nullif(g.line, '')), goaled.terms, 0::bigint
        FROM goaled JOIN goals.goals AS g USING (goal_id)
        UNION ALL
        SELECT 'todo:' || t.todo_id, 'todo', t.state_at,
            CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
            concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, '')),
            todoed.terms, 0::bigint
        FROM todoed JOIN goals.todos AS t USING (todo_id)
        UNION ALL
        SELECT 'decision:' || d.decision_id, 'decision', d.at,
            CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
            coalesce(d.sentence, d.data::text), decided.terms, d.decision_id
        FROM decided JOIN goals.decisions AS d USING (decision_id)
    ), lexical AS (
        SELECT hits.ref, hits.kind, hits.at, hits.grade, hits.body,
            row_number() OVER (ORDER BY hits.terms DESC, hits.at DESC, hits.kind COLLATE "C", hits.id DESC,
                                     hits.ref COLLATE "C") AS lex_rank
        FROM hits
        ORDER BY lex_rank
        LIMIT 50
    ), near_1024 AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector AS distance
        FROM memory.embeddings AS e, holders
        WHERE public.vector_dims(search.query_vector) = 1024 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), near_2048 AS (
        SELECT e.kind, e.item_id, e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END AS distance
        FROM memory.embeddings_2048 AS e, holders
        WHERE public.vector_dims(search.query_vector) = 2048 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END
        LIMIT 50
    ), near AS (
        SELECT * FROM near_1024
        UNION ALL
        -- Text further than this from the query is unrelated for this model. Dropped before the legs are fused, so a text
        -- that only shares a word gains no second score and pushes no close text down. Other models are not calibrated.
        SELECT * FROM near_2048
        WHERE search.model !~ '(^|/)comsat-embed-ko-8b-preview$' OR near_2048.distance < 0.72
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near, holders, talk.messages AS m
        WHERE near.kind = 'msg' AND m.message_id = near.item_id
            AND m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.holder = ANY (holders.list)
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near, holders, memory.summaries AS s
        WHERE near.kind = 'sum' AND s.summary_id = near.item_id
            AND s.agent_id = public.lina_current_agent()
            AND s.holder = ANY (holders.list)
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near, holders, memory.lines AS l
        WHERE near.kind = 'line' AND l.line_id = near.item_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = ANY (holders.list)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near, holders, memory.pages AS p
        WHERE near.kind = 'page' AND p.page_id = near.item_id
            AND p.agent_id IN ('*', public.lina_current_agent())
            AND p.holder = ANY (holders.list)
    ), legs AS (
        SELECT lexical.ref, lexical.kind, lexical.at, lexical.grade, lexical.body, lexical.lex_rank AS rank
        FROM lexical
        UNION ALL
        SELECT meant.ref, meant.kind, meant.at, meant.grade, meant.body,
            row_number() OVER (ORDER BY meant.distance, meant.ref COLLATE "C") AS vec_rank
        FROM meant
    ), fused AS (
        SELECT legs.ref, legs.kind, legs.at, legs.grade, legs.body,
            sum(1.0 / (60 + legs.rank))::double precision AS score
        FROM legs
        GROUP BY legs.ref, legs.kind, legs.at, legs.grade, legs.body
    )
    SELECT fused.ref, fused.kind, fused.at, fused.grade, memory.excerpt(fused.body, wanted.terms), fused.score
    FROM fused, wanted
    ORDER BY fused.score DESC, fused.at DESC, fused.kind COLLATE "C", fused.ref COLLATE "C"
    LIMIT least(greatest(n, 1), 50);
END;
