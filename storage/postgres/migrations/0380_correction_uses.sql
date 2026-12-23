-- Record which consumer depends on which input, and capture prior uses when a correction or a forget moves a link
-- (lina#1543).
-- Rollback: stop writes; restore memory.correct_milestone, memory.support_claim and memory.current_milestone from 0347
-- and memory.forget_unsupported_claims with its trigger from 0325; drop the triggers lose_claims, lose_milestones and lose_pages, the
-- functions added here, then impact_captures, impact_runs, graph_events, dependencies and graph_scopes.
--
-- A scope is one agent and one holder (lina#144), so a sequence number reveals nothing about another person's records.
-- Lock order: source rows, graph_scopes, claims, dependencies, captures. Goals writers take the event lock first. A
-- forget takes that lock too, after its source rows, so it reaches for the scope only when it commits. A transaction
-- therefore makes at most one call that locks a page or a line (milestone_for, correct_milestone, support_claim), and
-- makes it before any other call that takes the scope: waiting for such a row while holding the scope can deadlock
-- with a forget. The same holds for any other function that locks a page or a line, such as set_compiled. A transaction
-- that calls correct_milestone or support_claim does not take the event lock, before or after.

CREATE TABLE memory.graph_scopes (
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    epoch uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),   -- replaced on restore
    generation bigint NOT NULL DEFAULT 1,
    last_seq bigint NOT NULL DEFAULT 0,
    quarantined_at timestamptz,                             -- the graph is not read while set
    PRIMARY KEY (agent_id, holder)
);

CREATE TABLE memory.dependencies (
    dep_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    holder text NOT NULL,
    consumer_kind text NOT NULL CHECK (consumer_kind IN ('milestone', 'task', 'reminder')),
    consumer_id uuid NOT NULL,
    field text NOT NULL CHECK (field IN ('due', 'deliver_at')),
    input_kind text NOT NULL CHECK (input_kind IN ('claim', 'milestone', 'task')),
    input_id uuid,
    selector jsonb,                                         -- a milestone by description, kept while nothing matches
    from_seq bigint NOT NULL,
    ended_seq bigint,
    FOREIGN KEY (agent_id, holder) REFERENCES memory.graph_scopes,
    CHECK (num_nonnulls(input_id, selector) = 1),
    CHECK (ended_seq > from_seq),
    -- Exactly these three keys, so that equality finds every match.
    CHECK (selector IS NULL OR (input_kind = 'milestone' AND coalesce(selector = jsonb_build_object(
        'page_id', (selector->>'page_id')::bigint,
        'deliverable', selector->>'deliverable',
        'kind', selector->>'kind'), false)))
);
CREATE UNIQUE INDEX dependencies_current ON memory.dependencies
    (agent_id, holder, input_kind, input_id, consumer_kind, consumer_id, field)
    WHERE ended_seq IS NULL AND input_id IS NOT NULL;
CREATE UNIQUE INDEX dependencies_selector ON memory.dependencies
    (agent_id, holder, selector, consumer_kind, consumer_id, field)
    WHERE ended_seq IS NULL AND selector IS NOT NULL;
CREATE INDEX dependencies_described_page ON memory.dependencies (((selector->>'page_id')::bigint))
    WHERE selector IS NOT NULL;
CREATE INDEX dependencies_consumer ON memory.dependencies (consumer_kind, consumer_id) WHERE ended_seq IS NULL;

CREATE TABLE memory.graph_events (
    agent_id text NOT NULL,
    holder text NOT NULL,
    seq bigint NOT NULL,
    event_id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    -- [{op: link|unlink, dep, consumer, ckind, input, ikind}], opaque ids only
    changes jsonb NOT NULL CHECK (jsonb_typeof(changes) = 'array' AND NOT changes @> '[null]'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (agent_id, holder, seq),
    FOREIGN KEY (agent_id, holder) REFERENCES memory.graph_scopes
);

CREATE TABLE memory.impact_runs (
    agent_id text NOT NULL,
    holder text NOT NULL,
    seq bigint NOT NULL,
    captured int NOT NULL CHECK (captured >= 0),
    PRIMARY KEY (agent_id, holder, seq),
    FOREIGN KEY (agent_id, holder, seq) REFERENCES memory.graph_events
);

CREATE TABLE memory.impact_captures (
    agent_id text NOT NULL,
    holder text NOT NULL,
    seq bigint NOT NULL,
    dep_id uuid NOT NULL,
    consumer_kind text NOT NULL CHECK (consumer_kind IN ('task', 'reminder')),
    consumer_id uuid NOT NULL,
    matched boolean NOT NULL,                               -- reached only through a selector
    settled_at timestamptz,
    PRIMARY KEY (agent_id, holder, seq, dep_id),
    FOREIGN KEY (agent_id, holder, seq) REFERENCES memory.impact_runs
);
CREATE INDEX impact_captures_open ON memory.impact_captures (consumer_kind, consumer_id) WHERE settled_at IS NULL;
CREATE INDEX impact_captures_pending ON memory.impact_captures (agent_id, holder, seq) WHERE settled_at IS NULL;

DO $$
DECLARE
    rel text;
BEGIN
    FOREACH rel IN ARRAY ARRAY['memory.graph_scopes', 'memory.dependencies', 'memory.graph_events',
                               'memory.impact_runs', 'memory.impact_captures'] LOOP
        EXECUTE format('REVOKE ALL ON %s FROM lina_app, PUBLIC', rel);
        EXECUTE format('GRANT SELECT ON %s TO lina_app', rel);
        PERFORM public.lina_apply_holder_rls(rel::regclass);
        EXECUTE format('CREATE POLICY lina_shared_rows ON %s FOR SELECT TO lina_app USING (agent_id = ''*'')', rel);
    END LOOP;
END $$;

-- Every writer locks a holder's shared scope before any other of that holder, so two transactions that touch several
-- scopes cannot deadlock, and holding the shared one keeps every writer of the holder out. The arguments add scopes
-- that a cascade reached outside the caller's.
CREATE FUNCTION memory.lock_graph_scopes(agents text[], holders text[]) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    k record;
BEGIN
    FOR k IN
        SELECT DISTINCT x.agent <> '*' AS own, x.agent COLLATE "C" AS agent, x.holder COLLATE "C" AS holder
        FROM (SELECT * FROM unnest($1, $2)
              UNION ALL SELECT '*', h FROM unnest($2) AS h
              UNION ALL VALUES ('*', public.lina_current_person()),
                               (public.lina_current_agent(), public.lina_current_person())) AS x(agent, holder)
        WHERE x.agent <> '' AND x.holder IS NOT NULL
        ORDER BY 1, 2, 3
    LOOP
        INSERT INTO memory.graph_scopes(agent_id, holder) VALUES (k.agent, k.holder) ON CONFLICT DO NOTHING;
        PERFORM 1 FROM memory.graph_scopes s WHERE s.agent_id = k.agent AND s.holder = k.holder FOR NO KEY UPDATE;
    END LOOP;
END $$;

CREATE FUNCTION memory.next_seq(agent text, holder text) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.graph_scopes s SET last_seq = s.last_seq + 1
    WHERE s.agent_id = $1 AND s.holder = $2 RETURNING s.last_seq
$$;

CREATE FUNCTION memory.graph_change(op text, d memory.dependencies) RETURNS jsonb
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object('op', $1, 'dep', ($2).dep_id, 'consumer', ($2).consumer_id, 'ckind', ($2).consumer_kind,
        'input', ($2).input_id, 'ikind', ($2).input_kind)
$$;

CREATE FUNCTION memory.milestone_selector(m memory.milestones) RETURNS jsonb
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object('page_id', ($1).project_page_id, 'deliverable', ($1).deliverable, 'kind', ($1).kind)
$$;

-- Walk current rows breadth first. Each row is returned once, at its shortest depth, so cycles and diamonds end.
-- A walk that passes a limit returns one level or row beyond it and stops. NULL means no limit. Each level is planned
-- with its own arrays, which lets PostgreSQL hash `seen`: a reused plan compares every pair of rows instead.
CREATE FUNCTION memory.dependents(agent text, holder text, kinds text[], ids uuid[], max_depth int, max_rows int)
RETURNS TABLE(dep_id uuid, consumer_kind text, consumer_id uuid, depth int)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
SET plan_cache_mode = force_custom_plan AS $$
#variable_conflict use_column
DECLARE
    frontier_kinds text[] := $3;
    frontier_ids uuid[] := $4;
    fresh uuid[];
    seen uuid[] := '{}';
    level int := 0;
BEGIN
    LOOP
        SELECT array_agg(n.dep_id), array_agg(n.consumer_kind), array_agg(n.consumer_id)
            INTO fresh, frontier_kinds, frontier_ids
        FROM (SELECT DISTINCT d.dep_id, d.consumer_kind, d.consumer_id
              FROM unnest(frontier_kinds, frontier_ids) AS f(kind, id)
              JOIN memory.dependencies d ON d.agent_id = $1 AND d.holder = $2
                  AND d.input_kind = f.kind AND d.input_id = f.id AND d.ended_seq IS NULL
              WHERE d.dep_id <> ALL (seen)
              LIMIT $6 + 1 - cardinality(seen)) AS n;
        EXIT WHEN fresh IS NULL;
        level := level + 1;
        seen := seen || fresh;
        RETURN QUERY SELECT n.*, level FROM unnest(fresh, frontier_kinds, frontier_ids) AS n;
        EXIT WHEN level > $5 OR cardinality(seen) > $6;
    END LOOP;
END $$;

-- Keep every task and reminder that used the given inputs, or whose selector describes a changed milestone.
-- The walk has no limit here: a consumer left out would act on the old value.
CREATE FUNCTION memory.capture(agent text, holder text, seq bigint, kinds text[], ids uuid[], selectors jsonb[])
RETURNS int LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    total int;
BEGIN
    INSERT INTO memory.impact_runs(agent_id, holder, seq, captured) VALUES ($1, $2, $3, 0);
    WITH hits AS MATERIALIZED (
        SELECT d.dep_id, d.consumer_kind, d.consumer_id FROM memory.dependencies d
        WHERE d.agent_id = $1 AND d.holder = $2 AND d.ended_seq IS NULL AND d.selector = ANY ($6)
    ), found AS (
        SELECT w.dep_id, w.consumer_kind, w.consumer_id, false AS matched
        FROM memory.dependents($1, $2, $4, $5, NULL, NULL) AS w
        UNION ALL
        SELECT h.dep_id, h.consumer_kind, h.consumer_id, true FROM hits AS h
        UNION ALL
        SELECT w.dep_id, w.consumer_kind, w.consumer_id, true
        FROM (SELECT array_agg(h.consumer_kind) AS kinds, array_agg(h.consumer_id) AS ids FROM hits AS h) AS r,
            memory.dependents($1, $2, r.kinds, r.ids, NULL, NULL) AS w
    )
    INSERT INTO memory.impact_captures(agent_id, holder, seq, dep_id, consumer_kind, consumer_id, matched)
    SELECT $1, $2, $3, f.dep_id, f.consumer_kind, f.consumer_id, bool_and(f.matched) FROM found AS f
    WHERE f.consumer_kind IN ('task', 'reminder')
    GROUP BY f.dep_id, f.consumer_kind, f.consumer_id;
    GET DIAGNOSTICS total = ROW_COUNT;
    UPDATE memory.impact_runs r SET captured = total WHERE r.agent_id = $1 AND r.holder = $2 AND r.seq = $3;
    RETURN total;
END $$;

-- An input that no longer exists: one event ends every link to it, after capturing its consumers.
CREATE FUNCTION memory.lose_input(kind text, agent text, holder text, id uuid, selector jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    this_seq bigint;
BEGIN
    PERFORM memory.lock_graph_scopes(ARRAY[$2], ARRAY[$3]);
    this_seq := memory.next_seq($2, $3);
    INSERT INTO memory.graph_events(agent_id, holder, seq, changes)
    SELECT $2, $3, this_seq, coalesce(jsonb_agg(memory.graph_change('unlink', d)), '[]')
    FROM memory.dependencies d
    WHERE d.agent_id = $2 AND d.holder = $3 AND d.ended_seq IS NULL AND d.input_kind = $1 AND d.input_id = $4;
    PERFORM memory.capture($2, $3, this_seq, ARRAY[$1], ARRAY[$4], ARRAY[$5]);
    UPDATE memory.dependencies d SET ended_seq = this_seq
    WHERE d.agent_id = $2 AND d.holder = $3 AND d.ended_seq IS NULL AND d.input_kind = $1 AND d.input_id = $4;
END $$;

-- On the tables themselves, so that every way of losing a claim is covered: a forgotten line, message, source or
-- span through memory.forget_unsupported_claims, and a forgotten page through its foreign keys. All these triggers
-- run at commit, when the transaction has every source row it needs.
CREATE FUNCTION memory.lose_claims() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- A replaced claim has no current consumer. With a deleted page the milestone is already gone, and
    -- memory.lose_pages captures the consumers of its description.
    PERFORM memory.lose_input('claim', OLD.agent_id, OLD.holder, OLD.claim_id,
        (SELECT memory.milestone_selector(m) FROM memory.milestones m
         WHERE m.milestone_id = OLD.milestone_id AND OLD.replaced_at IS NULL));
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER lose_claims AFTER DELETE ON memory.claims
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION memory.lose_claims();

CREATE FUNCTION memory.lose_milestones() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.lose_input('milestone', OLD.agent_id, OLD.holder, OLD.milestone_id, memory.milestone_selector(OLD));
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER lose_milestones AFTER DELETE ON memory.milestones
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION memory.lose_milestones();

-- A description repeats the deliverable's words, so it is deleted with its page, also when its link had already ended.
-- Nothing can match it any more: one event captures the consumers that still waited on it.
CREATE FUNCTION memory.lose_pages() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    described jsonb[];
    this_seq bigint;
BEGIN
    -- For every type of page: it may have been a project page when a transaction that is still open described it.
    PERFORM memory.lock_graph_scopes(ARRAY[OLD.agent_id], ARRAY[OLD.holder]);
    SELECT array_agg(DISTINCT d.selector) INTO described FROM memory.dependencies d
        WHERE d.selector IS NOT NULL AND (d.selector->>'page_id')::bigint = OLD.page_id
            AND d.agent_id = OLD.agent_id AND d.holder = OLD.holder AND d.ended_seq IS NULL;
    IF described IS NOT NULL THEN
        this_seq := memory.next_seq(OLD.agent_id, OLD.holder);
        INSERT INTO memory.graph_events(agent_id, holder, seq, changes)
            VALUES (OLD.agent_id, OLD.holder, this_seq, '[]');
        PERFORM memory.capture(OLD.agent_id, OLD.holder, this_seq, '{}', '{}', described);
    END IF;
    DELETE FROM memory.dependencies d
        WHERE d.selector IS NOT NULL AND (d.selector->>'page_id')::bigint = OLD.page_id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER lose_pages AFTER DELETE ON memory.pages
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION memory.lose_pages();

DROP TRIGGER forget_unsupported_claims ON memory.claim_evidence;
CREATE OR REPLACE FUNCTION memory.forget_unsupported_claims() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT FROM memory.claims c WHERE c.claim_id = OLD.claim_id) THEN
        PERFORM memory.lock_graph_scopes(ARRAY[OLD.agent_id], ARRAY[OLD.holder]);
        -- A concurrent forget may have removed the other origin while we waited.
        DELETE FROM memory.claims c WHERE c.claim_id = OLD.claim_id
            AND NOT EXISTS (SELECT FROM memory.claim_evidence e WHERE e.claim_id = c.claim_id);
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER forget_unsupported_claims AFTER DELETE ON memory.claim_evidence
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION memory.forget_unsupported_claims();

CREATE OR REPLACE FUNCTION memory.correct_milestone(milestone uuid, due_at timestamptz, due_date date, zone text,
    line_id bigint, origin_key text, source_key text)
RETURNS TABLE(seq bigint, claim uuid, replayed boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    caller_holder text := public.lina_current_person();
    scope text;
    described jsonb;
    prior uuid;
    since timestamptz;
    boundary timestamptz;
    this_seq bigint;
    new_claim uuid := gen_random_uuid();
    link memory.dependencies;
BEGIN
    -- The line, then the milestone, then the scope, as in memory.support_claim: a forget holds its lines before it reaches
    -- their page, and a forgotten page has deleted the milestone and takes the scope when it commits.
    SELECT l.agent_id INTO scope FROM memory.lines l
        WHERE l.line_id = $5
          AND l.agent_id IN ('*', public.lina_current_agent())
          AND l.holder = caller_holder
        FOR SHARE;
    PERFORM 1 FROM memory.milestones m
        WHERE m.milestone_id = $1 AND m.agent_id = scope AND m.holder = caller_holder FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'milestone or evidence outside scope' USING ERRCODE = 'insufficient_privilege';
    END IF;

    PERFORM memory.lock_graph_scopes(ARRAY[scope], ARRAY[caller_holder]);
    SELECT memory.milestone_selector(m) INTO described FROM memory.milestones m
        WHERE m.milestone_id = $1 FOR NO KEY UPDATE;
    SELECT c.claim_id, c.recorded_at INTO prior, since FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.replaced_at IS NULL FOR UPDATE;
    -- A claim that this transaction has already forgotten goes only at commit. It must not answer as a replay. The current
    -- one stays `prior` and counts as replaced, so that this event ends its links and its deletion captures nothing more.
    UPDATE memory.claims c SET replaced_at = clock_timestamp() WHERE c.claim_id = prior AND c.source_key = $7
        AND NOT EXISTS (SELECT FROM memory.claim_evidence e WHERE e.claim_id = c.claim_id);
    DELETE FROM memory.claims c WHERE c.milestone_id = $1 AND c.source_key = $7
        AND NOT EXISTS (SELECT FROM memory.claim_evidence e WHERE e.claim_id = c.claim_id);
    SELECT c.claim_id INTO claim FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.source_key = $7 FOR SHARE;
    replayed := FOUND;
    IF replayed THEN
        SELECT d.from_seq INTO seq FROM memory.dependencies d
            WHERE d.consumer_kind = 'milestone' AND d.consumer_id = $1 AND d.input_id = claim;
        RETURN NEXT;
        RETURN;
    END IF;

    -- Write the whole event first: the capture must see the old links, and its run refers to the event.
    this_seq := memory.next_seq(scope, caller_holder);
    link := ROW(gen_random_uuid(), scope, caller_holder, 'milestone', $1, 'due', 'claim', new_claim, NULL, this_seq, NULL);
    INSERT INTO memory.graph_events(agent_id, holder, seq, changes)
    SELECT scope, caller_holder, this_seq,
        coalesce(jsonb_agg(memory.graph_change('unlink', d)), '[]') || memory.graph_change('link', link)
    FROM memory.dependencies d
    WHERE d.agent_id = scope AND d.holder = caller_holder AND d.ended_seq IS NULL
        AND d.input_kind = 'claim' AND d.input_id = prior;
    -- The milestone too: before its first claim, and after a forgotten one, only its own consumers are linked.
    PERFORM memory.capture(scope, caller_holder, this_seq, ARRAY['claim', 'milestone'], ARRAY[prior, $1],
        ARRAY[described]);

    boundary := greatest(clock_timestamp(), since + interval '1 microsecond');
    UPDATE memory.claims c SET replaced_at = boundary WHERE c.claim_id = prior;
    INSERT INTO memory.claims(claim_id, agent_id, holder, milestone_id, due_at, due_date, zone, source_key, recorded_at)
        VALUES (new_claim, scope, caller_holder, $1, $2, $3, $4, $7, boundary);
    UPDATE memory.claims c SET replaced_by = new_claim WHERE c.claim_id = prior;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, holder, origin_key)
        VALUES (new_claim, $5, scope, caller_holder, $6);
    UPDATE memory.dependencies d SET ended_seq = this_seq
        WHERE d.agent_id = scope AND d.holder = caller_holder AND d.ended_seq IS NULL
            AND d.input_kind = 'claim' AND d.input_id = prior;
    INSERT INTO memory.dependencies SELECT link.*;
    seq := this_seq;
    claim := new_claim;
    RETURN NEXT;
END $$;

CREATE OR REPLACE FUNCTION memory.support_claim(claim uuid, line_id bigint, origin_key text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    scope text;
BEGIN
    SELECT l.agent_id INTO scope FROM memory.lines l
        WHERE l.line_id = $2
          AND l.agent_id IN ('*', public.lina_current_agent())
          AND l.holder = caller_holder
        FOR SHARE;
    IF NOT FOUND THEN RETURN false; END IF;
    -- A forgotten page has deleted the milestone and takes the scope when it commits, so wait for it before the scope.
    -- After the line, because a forget reaches the page from its lines.
    PERFORM 1 FROM memory.milestones m WHERE m.agent_id = scope AND m.holder = caller_holder
        AND m.milestone_id = (SELECT c.milestone_id FROM memory.claims c WHERE c.claim_id = $1)
        FOR KEY SHARE;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM memory.lock_graph_scopes(ARRAY[scope], ARRAY[caller_holder]);
    PERFORM 1 FROM memory.claims c
        WHERE c.claim_id = $1 AND c.agent_id = scope AND c.holder = caller_holder AND c.replaced_at IS NULL
        FOR SHARE;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, holder, origin_key)
        VALUES ($1, $2, scope, caller_holder, $3) ON CONFLICT DO NOTHING;
    RETURN FOUND;
END $$;

-- The scope alone keeps the claim: a correction and the commit of a forget both need it. A row lock here would wait
-- for a page being forgotten while that forget waits for the scope.
CREATE OR REPLACE FUNCTION memory.current_milestone(milestone uuid)
RETURNS TABLE(claim_id uuid, due_at timestamptz, due_date date, zone text, state text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.lock_graph_scopes(ARRAY[m.agent_id], ARRAY[m.holder]) FROM memory.milestones m
        WHERE m.milestone_id = $1
        AND m.agent_id IN ('*', public.lina_current_agent())
        AND m.holder = ANY (public.lina_current_holders());
    RETURN QUERY SELECT c.claim_id, c.due_at, c.due_date, c.zone, c.state
        FROM memory.claims c WHERE c.milestone_id = $1 AND c.replaced_at IS NULL
        AND c.agent_id IN ('*', public.lina_current_agent())
        AND c.holder = ANY (public.lina_current_holders());
END $$;

-- The scopes the caller may write in which this input exists. A task exists where it is itself a consumer.
CREATE FUNCTION memory.input_scopes(input_kind text, input_id uuid, selector jsonb)
RETURNS TABLE(agent_id text, holder text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT x.agent_id, x.holder FROM (
        SELECT m.agent_id, m.holder FROM memory.milestones m WHERE $1 = 'milestone' AND m.milestone_id = $2
        UNION
        SELECT c.agent_id, c.holder FROM memory.claims c
            WHERE $1 = 'claim' AND c.claim_id = $2 AND c.replaced_at IS NULL
        UNION
        SELECT d.agent_id, d.holder FROM memory.dependencies d
            WHERE $1 = 'task' AND d.consumer_kind = 'task' AND d.consumer_id = $2 AND d.ended_seq IS NULL
        UNION
        SELECT p.agent_id, p.holder FROM memory.pages p
            WHERE p.page_id = ($3->>'page_id')::bigint AND p.type = 'project'
    ) AS x
    WHERE x.agent_id IN ('*', public.lina_current_agent()) AND x.holder = public.lina_current_person()
$$;

-- Each new row writes one event. A row that is already current is returned and consumes no number. An input that
-- does not exist for the caller returns nothing. The graph cannot see a selector, so its event is empty.
-- Only the owner has goals, so nobody else registers a task or a reminder: their corrections would hold the owner's
-- consumer back, and the owner could not settle that.
CREATE FUNCTION memory.depend(consumer_kind text, consumer_id uuid, field text, input_kind text, input_id uuid,
    selector jsonb)
RETURNS SETOF uuid LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    s record;
    d memory.dependencies;
BEGIN
    IF $1 IN ('task', 'reminder') AND public.lina_current_person() IS DISTINCT FROM 'owner' THEN RETURN; END IF;
    PERFORM memory.lock_graph_scopes('{}', '{}');
    FOR s IN SELECT * FROM memory.input_scopes($4, $5, $6) LOOP
        SELECT * INTO d FROM memory.dependencies c
            WHERE c.agent_id = s.agent_id AND c.holder = s.holder AND c.ended_seq IS NULL
                AND c.consumer_kind = $1 AND c.consumer_id = $2 AND c.field = $3
                AND c.input_kind = $4 AND c.input_id IS NOT DISTINCT FROM $5 AND c.selector IS NOT DISTINCT FROM $6;
        IF NOT FOUND THEN
            INSERT INTO memory.dependencies(agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id,
                    selector, from_seq)
                VALUES (s.agent_id, s.holder, $1, $2, $3, $4, $5, $6, memory.next_seq(s.agent_id, s.holder))
                RETURNING * INTO d;
            INSERT INTO memory.graph_events(agent_id, holder, seq, changes) VALUES (d.agent_id, d.holder, d.from_seq,
                CASE WHEN d.input_id IS NULL THEN '[]' ELSE jsonb_build_array(memory.graph_change('link', d)) END);
        END IF;
        RETURN NEXT d.dep_id;
    END LOOP;
END $$;

-- The consumer itself lets go of an input, so nothing is captured. Captures already made stay unsettled. It lets go in
-- every agent's scope of the holder: another agent may have bound a shared task to a milestone the caller cannot see.
CREATE FUNCTION memory.undepend(consumer_kind text, consumer_id uuid, field text, input_kind text, input_id uuid,
    selector jsonb)
RETURNS SETOF uuid LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    d memory.dependencies;
    this_seq bigint;
BEGIN
    PERFORM memory.lock_graph_scopes('{}', '{}');
    FOR d IN
        SELECT c.* FROM memory.dependencies c
        WHERE c.holder = public.lina_current_person()
            AND c.ended_seq IS NULL AND c.consumer_kind = $1 AND c.consumer_id = $2 AND c.field = $3
            AND c.input_kind = $4 AND c.input_id IS NOT DISTINCT FROM $5 AND c.selector IS NOT DISTINCT FROM $6
    LOOP
        this_seq := memory.next_seq(d.agent_id, d.holder);
        UPDATE memory.dependencies c SET ended_seq = this_seq WHERE c.dep_id = d.dep_id;
        INSERT INTO memory.graph_events(agent_id, holder, seq, changes) VALUES (d.agent_id, d.holder, this_seq,
            CASE WHEN d.input_id IS NULL THEN '[]' ELSE jsonb_build_array(memory.graph_change('unlink', d)) END);
        RETURN NEXT d.dep_id;
    END LOOP;
END $$;

-- Waits for a correction that is capturing this consumer, then looks again. It ignores the caller's scope on purpose:
-- a capture the caller may not read must still hold the consumer back. It takes the holder's shared scope and not the
-- dependency rows, so one transaction can check many consumers in any order. A caller that also writes takes the event
-- lock before its first check, and every caller runs at READ COMMITTED: an older snapshot can miss a capture.
CREATE FUNCTION memory.consumer_fenced(kind text, id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM 1 FROM memory.graph_scopes s WHERE s.agent_id = '*' AND s.holder IN (
            SELECT d.holder FROM memory.dependencies d
            WHERE d.consumer_kind = $1 AND d.consumer_id = $2 AND d.ended_seq IS NULL)
        ORDER BY s.holder FOR SHARE;
    RETURN EXISTS (SELECT FROM memory.impact_captures c
                   WHERE c.consumer_kind = $1 AND c.consumer_id = $2 AND c.settled_at IS NULL);
END $$;

CREATE FUNCTION memory.settle_captures(agent text, holder text, kind text, id uuid, through bigint) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH settled AS (
        UPDATE memory.impact_captures c SET settled_at = clock_timestamp()
        WHERE c.agent_id = $1 AND c.holder = $2 AND c.consumer_kind = $3 AND c.consumer_id = $4 AND c.seq <= $5
            AND c.settled_at IS NULL
            AND $1 IN ('*', public.lina_current_agent()) AND $2 = public.lina_current_person()
        RETURNING 1
    )
    SELECT count(*) FROM settled
$$;

CREATE FUNCTION memory.milestone_scope(milestone uuid) RETURNS TABLE(agent_id text, holder text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.agent_id, m.holder FROM memory.milestones m WHERE m.milestone_id = $1
        AND m.agent_id IN ('*', public.lina_current_agent()) AND m.holder = ANY (public.lina_current_holders())
$$;

-- What one read is pinned to. `covered` is false when the revision's run, or one of its captures, is missing.
CREATE FUNCTION memory.impact_pin(agent text, holder text, seq bigint, kind text, id uuid)
RETURNS TABLE(read uuid, epoch uuid, generation bigint, last_seq bigint, covered boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT encode(substr(sha256(convert_to(jsonb_build_array(s.epoch, s.generation, s.last_seq, $1, $2, $3, $4, $5,
            public.lina_current_agent(), public.lina_current_holders())::text, 'UTF8')), 1, 16), 'hex')::uuid,
        s.epoch, s.generation, s.last_seq,
        coalesce((SELECT r.captured = (SELECT count(*) FROM memory.impact_captures c
                                       WHERE c.agent_id = $1 AND c.holder = $2 AND c.seq = $3)
                  FROM memory.impact_runs r WHERE r.agent_id = $1 AND r.holder = $2 AND r.seq = $3), false)
    FROM memory.graph_scopes s
    WHERE s.agent_id = $1 AND s.holder = $2
        AND $1 IN ('*', public.lina_current_agent()) AND $2 = ANY (public.lina_current_holders())
$$;

-- Unsettled captures up to a revision: its new matches, or everything else.
CREATE FUNCTION memory.impact_captured(agent text, holder text, seq bigint, new_matches boolean)
RETURNS TABLE(dep_id uuid, consumer_kind text, consumer_id uuid)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT c.dep_id, c.consumer_kind, c.consumer_id FROM memory.impact_captures c
    WHERE c.agent_id = $1 AND c.holder = $2 AND c.seq <= $3 AND c.settled_at IS NULL
        AND (c.seq = $3 AND c.matched) = $4
        AND $1 IN ('*', public.lina_current_agent()) AND $2 = ANY (public.lina_current_holders())
$$;

CREATE FUNCTION memory.impact_current(agent text, holder text, kind text, id uuid, max_depth int, max_rows int)
RETURNS TABLE(dep_id uuid, consumer_kind text, consumer_id uuid, depth int)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT w.* FROM memory.dependents($1, $2, ARRAY[$3], ARRAY[$4], $5, $6) AS w
    WHERE $1 IN ('*', public.lina_current_agent()) AND $2 = ANY (public.lina_current_holders())
$$;

REVOKE ALL ON FUNCTION memory.lock_graph_scopes, memory.next_seq, memory.graph_change, memory.milestone_selector,
    memory.dependents, memory.capture, memory.lose_input, memory.lose_claims, memory.lose_milestones,
    memory.lose_pages, memory.input_scopes, memory.depend, memory.undepend, memory.consumer_fenced, memory.settle_captures,
    memory.milestone_scope, memory.impact_pin, memory.impact_captured, memory.impact_current FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.depend, memory.undepend, memory.consumer_fenced, memory.settle_captures,
    memory.milestone_scope, memory.impact_pin, memory.impact_captured, memory.impact_current TO lina_app;

-- Existing milestones and task deadlines become the first event of each scope. A deadline whose milestone was forgotten
-- belongs to the scope of its goal's agent. Only the owner has goals.
INSERT INTO memory.graph_scopes(agent_id, holder, last_seq)
SELECT m.agent_id, m.holder, 1 FROM memory.milestones m
WHERE EXISTS (SELECT FROM memory.claims c WHERE c.milestone_id = m.milestone_id AND c.replaced_at IS NULL)
    OR EXISTS (SELECT FROM goals.task_deadlines t WHERE t.milestone_id = m.milestone_id)
UNION
SELECT g.agent, 'owner', 1 FROM goals.task_deadlines t JOIN goals.tasks k USING (task_id) JOIN goals.goals g USING (goal_id)
WHERE t.claim_id IS NOT NULL AND NOT EXISTS (SELECT FROM memory.milestones m WHERE m.milestone_id = t.milestone_id);
INSERT INTO memory.graph_scopes(agent_id, holder)
SELECT DISTINCT '*', s.holder FROM memory.graph_scopes s ON CONFLICT DO NOTHING;
INSERT INTO memory.dependencies(agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id, from_seq)
SELECT c.agent_id, c.holder, 'milestone', c.milestone_id, 'due', 'claim', c.claim_id, 1
FROM memory.claims c WHERE c.replaced_at IS NULL
UNION ALL
SELECT m.agent_id, m.holder, 'task', t.task_id, 'due', 'milestone', m.milestone_id, 1
FROM goals.task_deadlines t JOIN memory.milestones m USING (milestone_id)
UNION ALL
SELECT m.agent_id, m.holder, 'reminder', t.follow_up_id, 'deliver_at', 'task', t.task_id, 1
FROM goals.task_deadlines t JOIN memory.milestones m USING (milestone_id) WHERE t.follow_up_id IS NOT NULL;
INSERT INTO memory.graph_events(agent_id, holder, seq, changes)
SELECT s.agent_id, s.holder, 1, coalesce(jsonb_agg(memory.graph_change('link', d)) FILTER (WHERE d.dep_id IS NOT NULL), '[]')
FROM memory.graph_scopes s LEFT JOIN memory.dependencies d USING (agent_id, holder)
WHERE s.last_seq = 1 GROUP BY s.agent_id, s.holder;
-- A deadline computed from an older claim missed its correction, so capture it now.
INSERT INTO memory.impact_runs(agent_id, holder, seq, captured)
SELECT e.agent_id, e.holder, e.seq, 0 FROM memory.graph_events e;
INSERT INTO memory.impact_captures(agent_id, holder, seq, dep_id, consumer_kind, consumer_id, matched)
SELECT d.agent_id, d.holder, 1, d.dep_id, d.consumer_kind, d.consumer_id, false
FROM goals.task_deadlines t
JOIN memory.dependencies d ON (d.consumer_kind, d.consumer_id) IN (('task', t.task_id), ('reminder', t.follow_up_id))
LEFT JOIN memory.claims c ON c.milestone_id = t.milestone_id AND c.replaced_at IS NULL
WHERE t.claim_id IS DISTINCT FROM c.claim_id;
-- So did one whose milestone was forgotten. No link is left to name, so each capture gets an id of its own.
INSERT INTO memory.impact_captures(agent_id, holder, seq, dep_id, consumer_kind, consumer_id, matched)
SELECT g.agent, 'owner', 1, gen_random_uuid(), u.kind, u.id, false
FROM goals.task_deadlines t JOIN goals.tasks k USING (task_id) JOIN goals.goals g USING (goal_id)
CROSS JOIN LATERAL (VALUES ('task', t.task_id), ('reminder', t.follow_up_id)) AS u(kind, id)
WHERE u.id IS NOT NULL AND t.claim_id IS NOT NULL
    AND NOT EXISTS (SELECT FROM memory.milestones m WHERE m.milestone_id = t.milestone_id);
UPDATE memory.impact_runs r SET captured = (SELECT count(*) FROM memory.impact_captures c
    WHERE c.agent_id = r.agent_id AND c.holder = r.holder AND c.seq = r.seq);
