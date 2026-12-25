-- Record which task and reminder used which milestone value, and capture them when it changes (lina#1543).
-- PostgreSQL is the authority: a change commits its claim, its captures and one ordered event together.
-- Lock order: the forget lock, the messages a forget names, events lock (goals writers, and a forget), the graph lock
-- below, memory source rows, graph_scopes by (agent_id, holder), milestones and claims, dependencies by dep_id, captures,
-- goals.task_deadlines, follow-ups, public.outgoing.
-- A transaction that needs several scopes, or the rows of several consumers, takes them in one call.
-- Rollback: restore memory.correct_milestone from 0347 and memory.forget_unsupported_claims from 0325, drop
-- triggers lock_milestone_scope and erase_descriptions, then drop the functions and the five tables created here.

-- Each holder has its own sequence, so nobody learns of another holder's changes from a number.
CREATE TABLE memory.graph_scopes (
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    epoch uuid NOT NULL DEFAULT gen_random_uuid(),   -- replaced on restore (lina#1754)
    generation bigint NOT NULL DEFAULT 1 CHECK (generation >= 1),
    last_seq bigint NOT NULL DEFAULT 0 CHECK (last_seq >= 0),
    quarantined_at timestamptz,                      -- the graph is not read while set (lina#1536)
    PRIMARY KEY (agent_id, holder)
);

CREATE TABLE memory.dependencies (
    dep_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    consumer_kind text NOT NULL CHECK (consumer_kind IN ('milestone', 'task', 'reminder')),
    consumer_id uuid NOT NULL,
    field text NOT NULL CHECK (field IN ('due', 'deliver_at')),
    input_kind text NOT NULL CHECK (input_kind IN ('claim', 'milestone', 'task')),
    input_id uuid,
    selector jsonb,                   -- {"page_id", "deliverable", "kind"}: a binding by description
    from_seq bigint NOT NULL,
    ended_seq bigint,
    FOREIGN KEY (agent_id, holder) REFERENCES memory.graph_scopes,
    CHECK (num_nonnulls(input_id, selector) = 1),
    CHECK (ended_seq IS NULL OR ended_seq > from_seq)
);
CREATE UNIQUE INDEX dependencies_current ON memory.dependencies
    (agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id) WHERE ended_seq IS NULL AND input_id IS NOT NULL;
CREATE UNIQUE INDEX dependencies_selector ON memory.dependencies
    (agent_id, holder, selector, consumer_kind, consumer_id, field) WHERE ended_seq IS NULL AND selector IS NOT NULL;
CREATE INDEX dependencies_described ON memory.dependencies ((selector->'page_id')) WHERE selector IS NOT NULL;
CREATE INDEX dependencies_input ON memory.dependencies (agent_id, holder, input_kind, input_id) WHERE ended_seq IS NULL;
CREATE INDEX dependencies_consumer ON memory.dependencies (consumer_kind, consumer_id) WHERE ended_seq IS NULL;
CREATE INDEX dependencies_claim ON memory.dependencies (input_id) WHERE input_kind = 'claim';

CREATE TABLE memory.graph_events (
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    seq bigint NOT NULL CHECK (seq >= 1),
    event_id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    -- [{op: link|unlink, dep, consumer, ckind, input, ikind}], opaque ids only. The graph follows links between
    -- identified records, so a binding by description writes [].
    changes jsonb NOT NULL CHECK (jsonb_typeof(changes) = 'array' AND NOT changes @> '[null]'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (agent_id, holder, seq),
    FOREIGN KEY (agent_id, holder) REFERENCES memory.graph_scopes
);

CREATE TABLE memory.impact_runs (
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    seq bigint NOT NULL,
    milestone_id uuid,                               -- whose value changed; NULL for the links an upgrade found
    captured int NOT NULL CHECK (captured >= 0),
    PRIMARY KEY (agent_id, holder, seq),
    FOREIGN KEY (agent_id, holder, seq) REFERENCES memory.graph_events
);

CREATE TABLE memory.impact_captures (
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    seq bigint NOT NULL,
    dep_id uuid NOT NULL REFERENCES memory.dependencies,
    consumer_kind text NOT NULL,
    consumer_id uuid NOT NULL,
    settled_at timestamptz,
    PRIMARY KEY (agent_id, holder, seq, dep_id),
    FOREIGN KEY (agent_id, holder, seq) REFERENCES memory.impact_runs
);
CREATE INDEX impact_captures_open ON memory.impact_captures (consumer_kind, consumer_id) WHERE settled_at IS NULL;

-- The app reads through row security and writes only through the functions below. Events stay with the owner.
REVOKE ALL ON memory.graph_scopes, memory.dependencies, memory.graph_events, memory.impact_runs,
    memory.impact_captures FROM lina_app, PUBLIC;
GRANT SELECT ON memory.graph_scopes, memory.dependencies, memory.impact_runs, memory.impact_captures TO lina_app;
CREATE POLICY lina_shared_rows ON memory.graph_scopes FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.dependencies FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.impact_runs FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.impact_captures FOR SELECT TO lina_app USING (agent_id = '*');
-- The shared policy's rule, evaluated once per query: a walk reads up to 10,000 rows.
CREATE POLICY lina_holder_select ON memory.dependencies AS RESTRICTIVE FOR SELECT
    USING (holder = ANY ((SELECT public.lina_current_holders())::text[]));
CREATE POLICY lina_holder_select ON memory.impact_captures AS RESTRICTIVE FOR SELECT
    USING (holder = ANY ((SELECT public.lina_current_holders())::text[]));
SELECT public.lina_apply_holder_rls('memory.dependencies'::regclass);
SELECT public.lina_apply_holder_rls('memory.graph_scopes'::regclass);
SELECT public.lina_apply_holder_rls('memory.graph_events'::regclass);
SELECT public.lina_apply_holder_rls('memory.impact_runs'::regclass);
SELECT public.lina_apply_holder_rls('memory.impact_captures'::regclass);

-- Links that already exist become each scope's first event. A deadline goes to its milestone's scope only when the
-- agent and the person of its goal can read that milestone. When it is forgotten, or belongs to another agent or person,
-- its opaque ids go to the shared scope of the goal's own person, who can then clear the hold on its old date.
CREATE TEMPORARY TABLE bound_deadlines (task_id uuid, follow_up_id uuid, milestone_id uuid, claim_id uuid, readable boolean,
    agent_id text, holder text) ON COMMIT DROP;
INSERT INTO bound_deadlines
SELECT d.task_id, d.follow_up_id, d.milestone_id, d.claim_id, m.milestone_id IS NOT NULL AS readable,
    coalesce(m.agent_id, '*') AS agent_id, coalesce(m.holder, v.holder) AS holder
FROM goals.task_deadlines d JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
JOIN talk.conversations v USING (conversation_id)
LEFT JOIN memory.milestones m ON m.milestone_id = d.milestone_id AND m.agent_id IN ('*', g.agent)
    AND (m.holder = v.holder OR EXISTS (SELECT FROM memory.group_members b JOIN memory.people p USING (person_id)
        WHERE m.holder = 'group:' || b.group_id
            AND v.holder = CASE WHEN p.owner THEN 'owner' ELSE 'roster:' || p.person_id END));

INSERT INTO memory.graph_scopes (agent_id, holder, last_seq)
SELECT agent_id, holder, 1 FROM memory.milestones
UNION
SELECT agent_id, holder, 1 FROM bound_deadlines;

INSERT INTO memory.dependencies (agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id, from_seq)
SELECT c.agent_id, c.holder, 'milestone', c.milestone_id, 'due', 'claim', c.claim_id, 1
FROM memory.claims c WHERE c.replaced_at IS NULL
UNION ALL
SELECT b.agent_id, b.holder, 'task', b.task_id, 'due', 'milestone', b.milestone_id, 1 FROM bound_deadlines b
UNION ALL
SELECT b.agent_id, b.holder, 'reminder', b.follow_up_id, 'deliver_at', 'task', b.task_id, 1 FROM bound_deadlines b
WHERE b.follow_up_id IS NOT NULL;

INSERT INTO memory.graph_events (agent_id, holder, seq, changes)
SELECT s.agent_id, s.holder, 1, coalesce(jsonb_agg(jsonb_build_object('op', 'link', 'dep', d.dep_id,
        'consumer', d.consumer_id, 'ckind', d.consumer_kind, 'input', d.input_id, 'ikind', d.input_kind)
        ORDER BY d.dep_id) FILTER (WHERE d.dep_id IS NOT NULL), '[]')
FROM memory.graph_scopes s LEFT JOIN memory.dependencies d USING (agent_id, holder)
GROUP BY s.agent_id, s.holder;

-- A deadline computed from a claim that is no longer current missed its correction.
WITH stale AS (
    SELECT b.agent_id, b.holder, b.task_id, b.follow_up_id FROM bound_deadlines b
    LEFT JOIN memory.claims c ON b.readable AND c.milestone_id = b.milestone_id AND c.replaced_at IS NULL
    WHERE b.claim_id IS DISTINCT FROM c.claim_id
), missed AS (
    SELECT d.agent_id, d.holder, d.dep_id, d.consumer_kind, d.consumer_id
    FROM memory.dependencies d JOIN stale t ON d.agent_id = t.agent_id AND d.holder = t.holder
        AND ((d.consumer_kind = 'task' AND d.consumer_id = t.task_id)
             OR (d.consumer_kind = 'reminder' AND d.consumer_id = t.follow_up_id))
), runs AS (
    INSERT INTO memory.impact_runs (agent_id, holder, seq, captured)
    SELECT s.agent_id, s.holder, 1, count(m.dep_id)
    FROM memory.graph_scopes s LEFT JOIN missed m USING (agent_id, holder)
    GROUP BY s.agent_id, s.holder
)
INSERT INTO memory.impact_captures (agent_id, holder, seq, dep_id, consumer_kind, consumer_id)
SELECT agent_id, holder, 1, dep_id, consumer_kind, consumer_id FROM missed;

-- The graph lock. A correction reads its source rows and then waits for a scope. A delete holds source rows as its cascade
-- reaches a scope. Whatever the order of the rows, the two could deadlock, so they never overlap: corrections and
-- bindings share this lock before their first row, and a transaction that deletes pages, lines or what lines cite takes
-- it alone before its first delete.
CREATE FUNCTION memory.share_graph() RETURNS void
LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT pg_advisory_xact_lock_shared(hashtextextended('memory.graph', 0))
$$;

CREATE FUNCTION memory.lock_graph() RETURNS void
LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT pg_advisory_xact_lock(hashtextextended('memory.graph', 0))
$$;

-- Locks the messages a forget names, or gives the first one of another agent and locks none. The forget refuses that one.
-- talk.forget_message does too, but locks the row to find out, and under the events lock that could deadlock with an edit.
CREATE FUNCTION talk.lock_named_messages(uids text[]) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    other text;
BEGIN
    SELECT m.uid INTO other FROM talk.messages m
        WHERE m.uid = ANY (uids) AND m.agent_id IS DISTINCT FROM public.lina_current_agent() ORDER BY m.message_id LIMIT 1;
    IF other IS NULL THEN
        PERFORM FROM talk.messages m WHERE m.uid = ANY (uids) ORDER BY m.message_id FOR UPDATE;
    END IF;
    RETURN other;
END $$;

-- Whether the caller may use a scope. An agent uses only scopes it can read. A shared caller, such as the dispatcher,
-- works for everyone.
CREATE FUNCTION memory.may_use_scope(scope text, scope_holder text) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT public.lina_current_agent() IS NULL
        OR ($1 IN ('*', public.lina_current_agent()) AND $2 = ANY (public.lina_current_holders()))
$$;

CREATE FUNCTION memory.lock_scope(scope text, scope_holder text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO memory.graph_scopes (agent_id, holder) VALUES (scope, scope_holder) ON CONFLICT DO NOTHING;
    PERFORM 1 FROM memory.graph_scopes s WHERE s.agent_id = scope AND s.holder = scope_holder FOR UPDATE;
END $$;

-- The number is taken under the scope's row lock and returns with a rollback, so a scope has no gap or repeat.
CREATE FUNCTION memory.next_seq(scope text, scope_holder text) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO memory.graph_scopes AS s (agent_id, holder, last_seq) VALUES ($1, $2, 1)
    ON CONFLICT (agent_id, holder) DO UPDATE SET last_seq = s.last_seq + 1
    RETURNING last_seq
$$;

-- Every current link reachable from one input, each once with the level it was found at. A recursive query cannot
-- both drop repeated nodes and know its depth, so this walks level by level. A walk that passes a limit stops just
-- after it, so the caller can see that it did. Row security applies to a caller other than the owner.
-- Each level is planned for its own size: a plan a connection kept from a small scope took seconds on 10,000 rows.
CREATE FUNCTION memory.dependents(scope text, scope_holder text, kind text, id uuid, max_depth int DEFAULT NULL, max_rows int DEFAULT NULL)
RETURNS TABLE(depth int, dep_id uuid, consumer_kind text, consumer_id uuid)
LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp SET plan_cache_mode = force_custom_plan AS $$
#variable_conflict use_column
DECLARE
    seen_kinds text[] := ARRAY[kind];
    seen_ids uuid[] := ARRAY[id];
    front_kinds text[] := seen_kinds;
    front_ids uuid[] := seen_ids;
    deps uuid[];
    kinds text[];
    ids uuid[];
    level int := 0;
    total int := 0;
BEGIN
    LOOP
        level := level + 1;
        SELECT array_agg(n.dep_id), array_agg(n.consumer_kind), array_agg(n.consumer_id) INTO deps, kinds, ids
        FROM (SELECT d.dep_id, d.consumer_kind, d.consumer_id
              FROM unnest(front_kinds, front_ids) AS f(kind, id)
              JOIN memory.dependencies d ON d.agent_id = scope AND d.holder = scope_holder
                  AND d.input_kind = f.kind AND d.input_id = f.id
              WHERE d.ended_seq IS NULL
              LIMIT max_rows + 1 - total) AS n;
        EXIT WHEN deps IS NULL;
        RETURN QUERY SELECT level, u.d, u.k, u.i FROM unnest(deps, kinds, ids) AS u(d, k, i);
        total := total + cardinality(deps);
        EXIT WHEN level > max_depth OR total > max_rows;
        SELECT array_agg(n.k), array_agg(n.i) INTO front_kinds, front_ids
        FROM (SELECT u.k, u.i FROM unnest(kinds, ids) AS u(k, i)
              EXCEPT SELECT s.k, s.i FROM unnest(seen_kinds, seen_ids) AS s(k, i)) AS n;
        EXIT WHEN front_ids IS NULL;
        seen_kinds := seen_kinds || front_kinds;
        seen_ids := seen_ids || front_ids;
    END LOOP;
END $$;

-- The consumers bound by a description that this milestone, or this current claim's milestone, matches, and what
-- depends on them. They are apart from memory.dependents because the graph holds only links between known records.
CREATE FUNCTION memory.described_dependents(scope text, scope_holder text, kind text, id uuid, max_depth int DEFAULT NULL, max_rows int DEFAULT NULL)
RETURNS TABLE(depth int, dep_id uuid, consumer_kind text, consumer_id uuid)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH matched AS (
        SELECT d.dep_id, d.consumer_kind, d.consumer_id
        FROM memory.milestones m JOIN memory.dependencies d
            ON d.agent_id = m.agent_id AND d.holder = m.holder AND d.ended_seq IS NULL
                AND d.selector = jsonb_build_object('page_id', m.project_page_id, 'deliverable', m.deliverable, 'kind', m.kind)
        WHERE m.agent_id = $1 AND m.holder = $2 AND m.milestone_id = CASE $3 WHEN 'milestone' THEN $4
            WHEN 'claim' THEN (SELECT c.milestone_id FROM memory.claims c WHERE c.claim_id = $4 AND c.replaced_at IS NULL) END
    )
    SELECT 1, m.dep_id, m.consumer_kind, m.consumer_id FROM matched m
    UNION
    SELECT w.depth + 1, w.dep_id, w.consumer_kind, w.consumer_id
    FROM matched m, memory.dependents($1, $2, m.consumer_kind, m.consumer_id, $5, $6) w
$$;

-- The milestone a claim gives its value to, also after the claim is gone.
CREATE FUNCTION memory.claim_milestone(claim uuid) RETURNS uuid
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((SELECT c.milestone_id FROM memory.claims c WHERE c.claim_id = $1),
        (SELECT d.consumer_id FROM memory.dependencies d WHERE d.input_kind = 'claim' AND d.input_id = $1 LIMIT 1))
$$;

-- Capture the tasks and reminders that use this input, by a link or by a description it matches. The row locks make
-- a send-time check wait for the commit.
CREATE FUNCTION memory.capture(scope text, scope_holder text, seq bigint, kind text, id uuid) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    deps uuid[];
    n int;
BEGIN
    -- A page delete can have removed the claim already. Its link still names the milestone.
    INSERT INTO memory.impact_runs (agent_id, holder, seq, milestone_id, captured) VALUES ($1, $2, $3,
        CASE $4 WHEN 'milestone' THEN $5 ELSE memory.claim_milestone($5) END, 0);
    SELECT array_agg(DISTINCT u.dep_id) INTO deps FROM (
        SELECT w.dep_id, w.consumer_kind FROM memory.dependents($1, $2, $4, $5) w
        UNION ALL
        SELECT w.dep_id, w.consumer_kind FROM memory.described_dependents($1, $2, $4, $5) w
    ) u WHERE u.consumer_kind IN ('task', 'reminder');

    PERFORM 1 FROM memory.dependencies d WHERE d.dep_id = ANY (deps) ORDER BY d.dep_id FOR UPDATE;
    INSERT INTO memory.impact_captures (agent_id, holder, seq, dep_id, consumer_kind, consumer_id)
        SELECT $1, $2, $3, d.dep_id, d.consumer_kind, d.consumer_id
        FROM memory.dependencies d WHERE d.dep_id = ANY (deps);
    GET DIAGNOSTICS n = ROW_COUNT;
    UPDATE memory.impact_runs r SET captured = n WHERE r.agent_id = $1 AND r.holder = $2 AND r.seq = $3;
    RETURN n;
END $$;

-- End one claim's links at this event and return their changes.
CREATE FUNCTION memory.end_claim_links(claim uuid, seq bigint) RETURNS jsonb
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH ended AS (
        UPDATE memory.dependencies d SET ended_seq = $2
        WHERE d.input_kind = 'claim' AND d.input_id = $1 AND d.ended_seq IS NULL
        RETURNING d.*
    )
    SELECT coalesce(jsonb_agg(jsonb_build_object('op', 'unlink', 'dep', e.dep_id, 'consumer', e.consumer_id,
        'ckind', e.consumer_kind, 'input', e.input_id, 'ikind', e.input_kind) ORDER BY e.dep_id), '[]')
    FROM ended e
$$;

-- Lock every scope these tasks' bindings can touch, so binding reads a claim that no correction can replace meanwhile.
-- A task that was bound elsewhere can still have open captures there.
CREATE FUNCTION memory.lock_bindings(tasks uuid[], milestones uuid[]) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    s record;
BEGIN
    PERFORM memory.share_graph();
    FOR s IN
        SELECT u.agent_id, u.holder FROM (
            SELECT d.agent_id, d.holder FROM memory.dependencies d
            WHERE d.consumer_kind = 'task' AND d.consumer_id = ANY ($1) AND d.ended_seq IS NULL
            UNION
            SELECT c.agent_id, c.holder FROM memory.impact_captures c
            WHERE c.consumer_kind = 'task' AND c.consumer_id = ANY ($1) AND c.settled_at IS NULL
            UNION
            SELECT m.agent_id, m.holder FROM memory.milestones m WHERE m.milestone_id = ANY ($2)
        ) u WHERE memory.may_use_scope(u.agent_id, u.holder) ORDER BY u.agent_id COLLATE "C", u.holder COLLATE "C"
    LOOP
        PERFORM memory.lock_scope(s.agent_id, s.holder);
    END LOOP;
END $$;

-- Register that a task or reminder uses an input the caller can read. An input that is absent or hidden returns
-- NULL either way. Repeating a current link returns it and writes no event.
CREATE FUNCTION memory.depend(consumer_kind text, consumer_id uuid, input_kind text, input_id uuid, selector jsonb)
RETURNS uuid LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    scope text;
    row_holder text;
    used_field text := CASE $1 WHEN 'task' THEN 'due' WHEN 'reminder' THEN 'deliver_at' END;
    dep uuid;
    at_seq bigint;
BEGIN
    PERFORM memory.share_graph();
    IF used_field IS NULL OR $3 NOT IN ('milestone', 'task') THEN
        RAISE EXCEPTION 'a % cannot depend on a %', $1, $3 USING ERRCODE = 'check_violation';
    END IF;
    IF $5 IS NOT NULL THEN
        IF $5 - ARRAY['page_id', 'deliverable', 'kind'] <> '{}' OR jsonb_typeof($5->'page_id') IS DISTINCT FROM 'number'
            OR jsonb_typeof($5->'deliverable') IS DISTINCT FROM 'string' OR jsonb_typeof($5->'kind') IS DISTINCT FROM 'string' THEN
            RAISE EXCEPTION 'a description names page_id, deliverable and kind' USING ERRCODE = 'check_violation';
        END IF;
        IF $5->>'kind' NOT IN ('demo', 'final_delivery', 'release', 'review', 'other') THEN
            RAISE EXCEPTION 'no milestone has the kind %', $5->>'kind' USING ERRCODE = 'check_violation';
        END IF;
        SELECT p.agent_id, p.holder INTO scope, row_holder FROM memory.pages p
            WHERE $3 = 'milestone' AND p.page_id = ($5->>'page_id')::bigint AND p.type = 'project';
    ELSIF $3 = 'milestone' THEN
        SELECT m.agent_id, m.holder INTO scope, row_holder FROM memory.milestones m WHERE m.milestone_id = $4;
    ELSE
        SELECT d.agent_id, d.holder INTO scope, row_holder FROM memory.dependencies d
            WHERE d.consumer_kind = 'task' AND d.consumer_id = $4 AND d.ended_seq IS NULL
            LIMIT 1;
    END IF;
    IF scope IS NULL THEN
        -- The input may be gone while its link is still current.
        SELECT d.agent_id, d.holder INTO scope, row_holder FROM memory.dependencies d
            WHERE d.consumer_kind = $1 AND d.consumer_id = $2 AND d.ended_seq IS NULL
                AND d.input_kind = $3 AND d.input_id IS NOT DISTINCT FROM $4 AND d.selector IS NOT DISTINCT FROM $5;
    END IF;
    IF scope IS NULL OR NOT memory.may_use_scope(scope, row_holder) THEN
        RETURN NULL;
    END IF;

    PERFORM memory.lock_scope(scope, row_holder);
    SELECT d.dep_id INTO dep FROM memory.dependencies d
        WHERE d.agent_id = scope AND d.holder = row_holder AND d.consumer_kind = $1 AND d.consumer_id = $2 AND d.ended_seq IS NULL
            AND d.input_kind = $3 AND d.input_id IS NOT DISTINCT FROM $4 AND d.selector IS NOT DISTINCT FROM $5;
    IF FOUND THEN RETURN dep; END IF;
    -- What depends on a task is linked in the task's one scope. A second one would miss the changes of the other.
    IF $1 = 'task' AND EXISTS (SELECT FROM memory.dependencies d WHERE d.consumer_kind = 'task' AND d.consumer_id = $2
            AND d.ended_seq IS NULL AND (d.agent_id, d.holder) <> (scope, row_holder)) THEN
        RAISE EXCEPTION 'the task is bound in another scope' USING ERRCODE = 'check_violation';
    END IF;
    at_seq := memory.next_seq(scope, row_holder);
    INSERT INTO memory.dependencies (agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id, selector, from_seq)
        VALUES (scope, row_holder, $1, $2, used_field, $3, $4, $5, at_seq) RETURNING dep_id INTO dep;
    INSERT INTO memory.graph_events (agent_id, holder, seq, changes) VALUES (scope, row_holder, at_seq,
        CASE WHEN $4 IS NULL THEN '[]'::jsonb ELSE jsonb_build_array(jsonb_build_object('op', 'link', 'dep', dep,
            'consumer', $2, 'ckind', $1, 'input', $4, 'ikind', $3)) END);
    RETURN dep;
END $$;

-- End a current link. Its unsettled captures stay, so the change that caused them is still applied.
CREATE FUNCTION memory.undepend(consumer_kind text, consumer_id uuid, input_kind text, input_id uuid, selector jsonb) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    dep memory.dependencies;
    at_seq bigint;
BEGIN
    PERFORM memory.share_graph();
    SELECT * INTO dep FROM memory.dependencies d WHERE d.consumer_kind = $1 AND d.consumer_id = $2
        AND d.input_kind = $3 AND d.input_id IS NOT DISTINCT FROM $4 AND d.selector IS NOT DISTINCT FROM $5
        AND d.ended_seq IS NULL AND d.consumer_kind IN ('task', 'reminder') AND memory.may_use_scope(d.agent_id, d.holder);
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM memory.lock_scope(dep.agent_id, dep.holder);
    PERFORM 1 FROM memory.dependencies d WHERE d.dep_id = dep.dep_id AND d.ended_seq IS NULL FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;
    at_seq := memory.next_seq(dep.agent_id, dep.holder);
    UPDATE memory.dependencies d SET ended_seq = at_seq WHERE d.dep_id = dep.dep_id;
    INSERT INTO memory.graph_events (agent_id, holder, seq, changes) VALUES (dep.agent_id, dep.holder, at_seq,
        CASE WHEN dep.input_id IS NULL THEN '[]'::jsonb ELSE jsonb_build_array(jsonb_build_object('op', 'unlink',
            'dep', dep.dep_id, 'consumer', dep.consumer_id, 'ckind', dep.consumer_kind, 'input', dep.input_id,
            'ikind', dep.input_kind)) END);
    RETURN true;
END $$;

-- Which of these consumers have a committed change they have not taken in. The check and a capture lock the same rows
-- in the same order, so the check waits for a correction in flight, and the second statement then sees its captures.
-- That needs READ COMMITTED: under REPEATABLE READ the check would miss them.
-- A caller that checks several consumers in one transaction names them all at once. An agent learns nothing about a
-- consumer it cannot read.
CREATE FUNCTION memory.fenced_consumers(kinds text[], ids uuid[]) RETURNS TABLE(consumer_kind text, consumer_id uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
BEGIN
    PERFORM memory.share_graph();
    PERFORM 1 FROM memory.dependencies d
        WHERE (d.consumer_kind, d.consumer_id) IN (SELECT * FROM unnest($1, $2)) AND d.ended_seq IS NULL
            AND memory.may_use_scope(d.agent_id, d.holder)
        ORDER BY d.dep_id FOR SHARE;
    RETURN QUERY SELECT DISTINCT c.consumer_kind, c.consumer_id FROM memory.impact_captures c
        WHERE (c.consumer_kind, c.consumer_id) IN (SELECT * FROM unnest($1, $2)) AND c.settled_at IS NULL
            AND memory.may_use_scope(c.agent_id, c.holder);
END $$;

-- In every scope the caller may use: a consumer that was bound elsewhere can still have a capture there.
CREATE FUNCTION memory.settle_captures(kind text, id uuid) RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH settled AS (
        UPDATE memory.impact_captures c SET settled_at = clock_timestamp()
        WHERE c.consumer_kind = $1 AND c.consumer_id = $2 AND c.settled_at IS NULL
            AND memory.may_use_scope(c.agent_id, c.holder)
        RETURNING 1
    ) SELECT count(*) FROM settled
$$;

CREATE OR REPLACE FUNCTION memory.correct_milestone(milestone uuid, due_at timestamptz, due_date date, zone text,
    line_id bigint, origin_key text, source_key text)
RETURNS TABLE(seq bigint, claim uuid, replayed boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller_holder text := public.lina_current_person();
    scope text;
    prior uuid;
    since timestamptz;
    boundary timestamptz;
    dep uuid;
    ended jsonb;
BEGIN
    PERFORM memory.share_graph();
    SELECT p.agent_id INTO scope FROM memory.pages p JOIN memory.milestones m
        ON m.project_page_id = p.page_id AND m.agent_id = p.agent_id AND m.holder = p.holder
        WHERE m.milestone_id = $1
          AND p.agent_id IN ('*', public.lina_current_agent())
          AND p.holder = caller_holder
        FOR KEY SHARE OF p;
    PERFORM 1 FROM memory.lines l
        WHERE l.line_id = $5 AND l.agent_id = scope AND l.holder = caller_holder FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'milestone or evidence outside scope' USING ERRCODE = 'insufficient_privilege';
    END IF;

    PERFORM memory.lock_scope(scope, caller_holder);
    PERFORM 1 FROM memory.milestones m WHERE m.milestone_id = $1 FOR NO KEY UPDATE;
    SELECT c.claim_id INTO claim FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.source_key = $7 FOR SHARE;
    replayed := FOUND;
    IF replayed THEN
        seq := (SELECT d.from_seq FROM memory.dependencies d WHERE d.input_kind = 'claim' AND d.input_id = claim);
        RETURN NEXT;
        RETURN;
    END IF;

    seq := memory.next_seq(scope, caller_holder);
    INSERT INTO memory.graph_events (agent_id, holder, seq, changes) VALUES (scope, caller_holder, seq, '[]');
    -- From the milestone, so a consumer bound before the first claim is captured too.
    PERFORM memory.capture(scope, caller_holder, seq, 'milestone', $1);

    SELECT c.claim_id, c.recorded_at INTO prior, since FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.replaced_at IS NULL FOR UPDATE;
    boundary := greatest(clock_timestamp(), since + interval '1 microsecond');
    UPDATE memory.claims SET replaced_at = boundary WHERE claim_id = prior;
    INSERT INTO memory.claims(agent_id, holder, milestone_id, due_at, due_date, zone, source_key, recorded_at)
        VALUES (scope, caller_holder, $1, $2, $3, $4, $7, boundary) RETURNING claim_id INTO claim;
    UPDATE memory.claims SET replaced_by = claim WHERE claim_id = prior;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, holder, origin_key)
        VALUES (claim, $5, scope, caller_holder, $6);

    ended := memory.end_claim_links(prior, seq);
    INSERT INTO memory.dependencies (agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id, from_seq)
        VALUES (scope, caller_holder, 'milestone', $1, 'due', 'claim', claim, seq) RETURNING dep_id INTO dep;
    UPDATE memory.graph_events e SET changes = ended || jsonb_build_object('op', 'link', 'dep', dep,
        'consumer', $1, 'ckind', 'milestone', 'input', claim, 'ikind', 'claim')
        WHERE e.agent_id = scope AND e.holder = caller_holder AND e.seq = correct_milestone.seq;
    RETURN NEXT;
END $$;

CREATE OR REPLACE FUNCTION memory.forget_unsupported_claims() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone record;
    at_seq bigint;
BEGIN
    FOR gone IN SELECT s.agent_id, s.holder FROM (SELECT DISTINCT l.agent_id, l.holder FROM lost l) s
        ORDER BY s.agent_id COLLATE "C", s.holder COLLATE "C"
    LOOP
        PERFORM memory.lock_scope(gone.agent_id, gone.holder);
    END LOOP;
    PERFORM 1 FROM memory.claims c WHERE c.claim_id IN (SELECT claim_id FROM lost)
        ORDER BY c.claim_id FOR UPDATE;
    -- A concurrent cascade may have removed the other origin while we waited. A page that takes its milestones with
    -- it has already removed the claim, and only the link is left to find its consumers.
    FOR gone IN
        SELECT DISTINCT l.agent_id, l.holder, l.claim_id FROM lost l
        WHERE NOT EXISTS (SELECT FROM memory.claim_evidence e WHERE e.claim_id = l.claim_id)
            AND (EXISTS (SELECT FROM memory.claims c WHERE c.claim_id = l.claim_id)
                OR EXISTS (SELECT FROM memory.dependencies d
                    WHERE d.input_kind = 'claim' AND d.input_id = l.claim_id AND d.ended_seq IS NULL))
        ORDER BY l.agent_id, l.holder, l.claim_id
    LOOP
        at_seq := memory.next_seq(gone.agent_id, gone.holder);
        INSERT INTO memory.graph_events (agent_id, holder, seq, changes)
            VALUES (gone.agent_id, gone.holder, at_seq, '[]');
        PERFORM memory.capture(gone.agent_id, gone.holder, at_seq, 'claim', gone.claim_id);
        UPDATE memory.graph_events e SET changes = memory.end_claim_links(gone.claim_id, at_seq)
            WHERE e.agent_id = gone.agent_id AND e.holder = gone.holder AND e.seq = at_seq;
        DELETE FROM memory.claims c WHERE c.claim_id = gone.claim_id;
    END LOOP;
    RETURN NULL;
END $$;

-- A page delete reaches claims through its milestones. Capture the consumers bound by description while the milestone
-- they match can still be read.
CREATE FUNCTION memory.lock_milestone_scope() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    at_seq bigint;
BEGIN
    PERFORM memory.lock_scope(OLD.agent_id, OLD.holder);
    IF EXISTS (SELECT FROM memory.claims c WHERE c.milestone_id = OLD.milestone_id AND c.replaced_at IS NULL)
        AND EXISTS (SELECT FROM memory.described_dependents(OLD.agent_id, OLD.holder, 'milestone', OLD.milestone_id)) THEN
        at_seq := memory.next_seq(OLD.agent_id, OLD.holder);
        INSERT INTO memory.graph_events (agent_id, holder, seq, changes) VALUES (OLD.agent_id, OLD.holder, at_seq, '[]');
        PERFORM memory.capture(OLD.agent_id, OLD.holder, at_seq, 'milestone', OLD.milestone_id);
    END IF;
    RETURN OLD;
END $$;
CREATE TRIGGER lock_milestone_scope BEFORE DELETE ON memory.milestones
    FOR EACH ROW EXECUTE FUNCTION memory.lock_milestone_scope();

-- A description of a deleted page can never match again, and its words may be what a forget erases. End the links and
-- keep no word of any description, also of links that ended before. Runs after the cascade above took its captures.
CREATE FUNCTION memory.erase_descriptions() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    s record;
    at_seq bigint;
BEGIN
    FOR s IN
        SELECT d.agent_id, d.holder, array_agg(d.dep_id) AS deps, bool_or(d.ended_seq IS NULL) AS live
        FROM gone JOIN memory.dependencies d ON d.selector->'page_id' = to_jsonb(gone.page_id)
        GROUP BY d.agent_id, d.holder ORDER BY d.agent_id COLLATE "C", d.holder COLLATE "C"
    LOOP
        PERFORM memory.lock_scope(s.agent_id, s.holder);
        IF s.live THEN
            at_seq := memory.next_seq(s.agent_id, s.holder);
            INSERT INTO memory.graph_events (agent_id, holder, seq, changes) VALUES (s.agent_id, s.holder, at_seq, '[]');
        END IF;
        UPDATE memory.dependencies d SET selector = '{}', ended_seq = coalesce(d.ended_seq, at_seq)
            WHERE d.dep_id = ANY (s.deps);
    END LOOP;
    RETURN NULL;
END $$;
CREATE TRIGGER erase_descriptions AFTER DELETE ON memory.pages
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION memory.erase_descriptions();

REVOKE ALL ON FUNCTION memory.may_use_scope(text, text), memory.lock_scope(text, text), memory.next_seq(text, text),
    memory.capture(text, text, bigint, text, uuid), memory.end_claim_links(uuid, bigint), memory.lock_milestone_scope(),
    memory.erase_descriptions()
    FROM PUBLIC, lina_app;
REVOKE ALL ON FUNCTION memory.claim_milestone(uuid), memory.dependents(text, text, text, uuid, int, int),
    memory.described_dependents(text, text, text, uuid, int, int), memory.lock_bindings(uuid[], uuid[]),
    memory.depend(text, uuid, text, uuid, jsonb), memory.undepend(text, uuid, text, uuid, jsonb),
    memory.fenced_consumers(text[], uuid[]), memory.settle_captures(text, uuid), memory.share_graph(),
    memory.lock_graph(), talk.lock_named_messages(text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.claim_milestone(uuid), memory.dependents(text, text, text, uuid, int, int),
    memory.described_dependents(text, text, text, uuid, int, int), memory.lock_bindings(uuid[], uuid[]),
    memory.depend(text, uuid, text, uuid, jsonb), memory.undepend(text, uuid, text, uuid, jsonb),
    memory.fenced_consumers(text[], uuid[]), memory.settle_captures(text, uuid), memory.share_graph(),
    memory.lock_graph(), talk.lock_named_messages(text[]) TO lina_app;
