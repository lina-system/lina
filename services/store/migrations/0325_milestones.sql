-- Rollback: export the three tables after stopping writes, then remove the functions and tables.
CREATE TABLE memory.milestones (
    milestone_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT '*',
    project_page_id bigint NOT NULL REFERENCES memory.pages(page_id) ON DELETE CASCADE,
    deliverable text NOT NULL CHECK (length(btrim(deliverable)) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (kind IN ('demo', 'final_delivery', 'release', 'review', 'other')),
    occurrence int NOT NULL DEFAULT 1 CHECK (occurrence >= 1),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (agent_id, project_page_id, deliverable, kind, occurrence)
);

CREATE TABLE memory.claims (
    claim_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT '*',
    milestone_id uuid NOT NULL REFERENCES memory.milestones ON DELETE CASCADE,
    due_at timestamptz,
    due_date date,
    zone text,
    state text NOT NULL DEFAULT 'confirmed' CHECK (state IN ('proposed', 'confirmed', 'contested')),
    source_key text NOT NULL CHECK (btrim(source_key) <> ''),
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    replaced_by uuid REFERENCES memory.claims ON DELETE SET NULL,
    replaced_at timestamptz,
    CHECK (num_nonnulls(due_at, due_date) <= 1),
    CHECK ((due_at IS NULL) = (zone IS NULL) AND btrim(zone) <> ''),
    UNIQUE (milestone_id, source_key)
);
CREATE UNIQUE INDEX claims_one_current ON memory.claims(milestone_id) WHERE replaced_at IS NULL;
CREATE INDEX claims_replaced_by ON memory.claims(replaced_by) WHERE replaced_by IS NOT NULL;

CREATE TABLE memory.claim_evidence (
    claim_id uuid NOT NULL REFERENCES memory.claims ON DELETE CASCADE,
    line_id bigint NOT NULL REFERENCES memory.lines ON DELETE CASCADE,
    agent_id text NOT NULL DEFAULT '*',
    origin_key text NOT NULL CHECK (btrim(origin_key) <> ''),
    PRIMARY KEY (claim_id, line_id)
);
CREATE INDEX claim_evidence_line ON memory.claim_evidence(line_id);

REVOKE ALL ON memory.milestones, memory.claims, memory.claim_evidence FROM lina_app, PUBLIC;
GRANT SELECT ON memory.milestones, memory.claims, memory.claim_evidence TO lina_app;
CREATE POLICY lina_shared_rows ON memory.milestones FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.claims FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.claim_evidence FOR SELECT TO lina_app USING (agent_id = '*');

CREATE FUNCTION memory.forget_unsupported_claims() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM 1 FROM memory.claims c WHERE c.claim_id IN (SELECT claim_id FROM lost)
        ORDER BY c.claim_id FOR UPDATE;
    IF FOUND THEN
        -- A concurrent cascade may have removed the other origin while we waited.
        DELETE FROM memory.claims c WHERE c.claim_id IN (SELECT claim_id FROM lost)
            AND NOT EXISTS (SELECT FROM memory.claim_evidence e WHERE e.claim_id = c.claim_id);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_unsupported_claims() FROM PUBLIC;
CREATE TRIGGER forget_unsupported_claims AFTER DELETE ON memory.claim_evidence
    REFERENCING OLD TABLE AS lost FOR EACH STATEMENT EXECUTE FUNCTION memory.forget_unsupported_claims();

CREATE FUNCTION memory.milestone_for(page_id bigint, deliverable text, kind text, occurrence int, make boolean)
RETURNS uuid LANGUAGE plpgsql STRICT SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scope text;
BEGIN
    SELECT p.agent_id INTO scope FROM memory.pages p
        WHERE p.page_id = $1 AND p.type = 'project' AND p.agent_id IN ('*', public.lina_current_agent())
        FOR KEY SHARE;
    IF NOT FOUND THEN RETURN NULL; END IF;
    IF make THEN
        INSERT INTO memory.milestones(agent_id, project_page_id, deliverable, kind, occurrence)
            VALUES (scope, $1, $2, $3, $4) ON CONFLICT DO NOTHING;
    END IF;
    RETURN (SELECT m.milestone_id FROM memory.milestones m WHERE m.agent_id = scope
        AND m.project_page_id = $1 AND m.deliverable = $2 AND m.kind = $3 AND m.occurrence = $4);
END $$;

CREATE FUNCTION memory.milestone_candidates(page_slug text, wanted_deliverable text, wanted_kind text)
RETURNS TABLE(milestone_id uuid, deliverable text, kind text, occurrence int)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.milestone_id, m.deliverable, m.kind, m.occurrence
    FROM memory.milestones m JOIN memory.pages p ON p.page_id = m.project_page_id AND p.agent_id = m.agent_id
    WHERE p.slug = $1 AND p.agent_id IN ('*', public.lina_current_agent())
        AND ($2 IS NULL OR m.deliverable = $2) AND ($3 IS NULL OR m.kind = $3)
    ORDER BY m.deliverable, m.kind, m.occurrence
$$;

CREATE FUNCTION memory.correct_milestone(milestone uuid, due_at timestamptz, due_date date, zone text,
    line_id bigint, origin_key text, source_key text)
RETURNS TABLE(seq bigint, claim uuid, replayed boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scope text;
    prior uuid;
    since timestamptz;
    boundary timestamptz;
BEGIN
    -- A forget holding the line must still be able to clear the page's compiled summary.
    SELECT p.agent_id INTO scope FROM memory.pages p JOIN memory.milestones m
        ON m.project_page_id = p.page_id AND m.agent_id = p.agent_id
        WHERE m.milestone_id = $1 AND p.agent_id IN ('*', public.lina_current_agent()) FOR KEY SHARE OF p;
    PERFORM 1 FROM memory.lines l WHERE l.line_id = $5 AND l.agent_id = scope FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'milestone or evidence outside scope' USING ERRCODE = 'insufficient_privilege';
    END IF;

    -- Serialize even the first claim. No graph sequence is allocated until the event writer exists.
    PERFORM 1 FROM memory.milestones m WHERE m.milestone_id = $1 FOR NO KEY UPDATE;
    SELECT c.claim_id INTO claim FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.source_key = $7 FOR SHARE;
    replayed := FOUND;
    IF replayed THEN RETURN NEXT; RETURN; END IF;

    SELECT c.claim_id, c.recorded_at INTO prior, since FROM memory.claims c
        WHERE c.milestone_id = $1 AND c.replaced_at IS NULL FOR UPDATE;
    boundary := greatest(clock_timestamp(), since + interval '1 microsecond');
    UPDATE memory.claims SET replaced_at = boundary WHERE claim_id = prior;
    INSERT INTO memory.claims(agent_id, milestone_id, due_at, due_date, zone, source_key, recorded_at)
        VALUES (scope, $1, $2, $3, $4, $7, boundary) RETURNING claim_id INTO claim;
    UPDATE memory.claims SET replaced_by = claim WHERE claim_id = prior;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, origin_key)
        VALUES (claim, $5, scope, $6);
    RETURN NEXT;
END $$;

-- Corroboration is tied to the exact claim the caller checked. It cannot move a due date.
CREATE FUNCTION memory.support_claim(claim uuid, line_id bigint, origin_key text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    scope text;
BEGIN
    SELECT l.agent_id INTO scope FROM memory.lines l
        WHERE l.line_id = $2 AND l.agent_id IN ('*', public.lina_current_agent()) FOR SHARE;
    PERFORM 1 FROM memory.claims c
        WHERE c.claim_id = $1 AND c.agent_id = scope AND c.replaced_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO memory.claim_evidence(claim_id, line_id, agent_id, origin_key)
        VALUES ($1, $2, scope, $3) ON CONFLICT DO NOTHING;
    RETURN FOUND;
END $$;

CREATE FUNCTION memory.milestone_due(milestone uuid, known_at timestamptz)
RETURNS TABLE(claim_id uuid, due_at timestamptz, due_date date, zone text, state text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT c.claim_id, c.due_at, c.due_date, c.zone, c.state
    FROM memory.claims c
    WHERE c.milestone_id = $1 AND c.agent_id IN ('*', public.lina_current_agent())
        AND c.recorded_at <= $2 AND (c.replaced_at IS NULL OR c.replaced_at > $2)
$$;

CREATE FUNCTION memory.current_milestone(milestone uuid)
RETURNS TABLE(claim_id uuid, due_at timestamptz, due_date date, zone text, state text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Take a new snapshot after waiting for an in-flight replacement.
    PERFORM 1 FROM memory.milestones m WHERE m.milestone_id = $1
        AND m.agent_id IN ('*', public.lina_current_agent()) FOR SHARE;
    RETURN QUERY SELECT c.claim_id, c.due_at, c.due_date, c.zone, c.state
        FROM memory.claims c WHERE c.milestone_id = $1 AND c.replaced_at IS NULL
        AND c.agent_id IN ('*', public.lina_current_agent()) FOR SHARE;
END $$;

REVOKE ALL ON FUNCTION memory.milestone_for, memory.milestone_candidates, memory.correct_milestone,
    memory.support_claim, memory.milestone_due, memory.current_milestone FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.milestone_for, memory.milestone_candidates, memory.correct_milestone,
    memory.support_claim, memory.milestone_due, memory.current_milestone TO lina_app;
