-- Versioned learning findings in Memory, library proposals, owner custom-skill offers, and
-- withdrawal-safe diff/revert history (lina#155).
-- Rollback: drop triggers/functions added here; drop learning.review_spans,
-- learning.custom_skill_offers, learning.proposals, memory.finding_version_spans,
-- memory.finding_versions, memory.findings; drop learning.evidence.span_ids;
-- restore learning.on_goal_end() from 0278_learning_reviews.sql.

-- Exact memory.spans shown to a learning review (including notebook evidence spans whose
-- queueing learning.evidence rows belong to other sources), so deleting any shown span
-- withdraws the review even when it deferred with no finding saved or is still in flight.
CREATE TABLE learning.review_spans (
    review_id uuid NOT NULL REFERENCES learning.reviews (review_id) ON DELETE CASCADE,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    span_id bigint NOT NULL REFERENCES memory.spans (span_id) ON DELETE CASCADE,
    PRIMARY KEY (review_id, span_id)
);
CREATE INDEX review_spans_span ON learning.review_spans (span_id);

SELECT public.lina_apply_agent_rls('learning.review_spans');
REVOKE ALL ON learning.review_spans FROM lina_app;
GRANT SELECT ON learning.review_spans TO lina_app;

-- Optional exact memory.spans references captured on each learning evidence row.
ALTER TABLE learning.evidence
    ADD COLUMN span_ids bigint[] NOT NULL DEFAULT '{}';

-- A learned finding kept in Memory as data (never a file, prompt, or skill).
CREATE TABLE memory.findings (
    finding_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    finding_key text NOT NULL CHECK (btrim(finding_key) <> ''),
    current_version integer NOT NULL DEFAULT 1 CHECK (current_version >= 1),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'withdrawn')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, holder, finding_key),
    UNIQUE (finding_id, agent_id)
);

SELECT public.lina_apply_agent_rls('memory.findings');
SELECT public.lina_apply_holder_rls('memory.findings'::regclass);
REVOKE ALL ON memory.findings FROM lina_app;
GRANT SELECT ON memory.findings TO lina_app;

-- Immutable version history for a finding. Withdrawn passages are scrubbed in place when a
-- backing span or source is deleted, so withdrawn text never survives in history, diffs, or
-- previous_summary.
CREATE TABLE memory.finding_versions (
    finding_id uuid NOT NULL,
    version integer NOT NULL CHECK (version >= 1),
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    base_version integer CHECK (base_version IS NULL OR base_version = version - 1),
    title_origin_version integer CHECK (title_origin_version IS NULL OR title_origin_version <= version),
    rationale_origin_version integer CHECK (rationale_origin_version IS NULL OR rationale_origin_version <= version),
    review_id uuid REFERENCES learning.reviews (review_id) ON DELETE RESTRICT,
    author text NOT NULL CHECK (author IN ('review', 'owner', 'revert')),
    title text NOT NULL,
    summary text NOT NULL,
    previous_summary text,
    when_applies text NOT NULL DEFAULT '',
    steps text[] NOT NULL DEFAULT '{}',
    checks text[] NOT NULL DEFAULT '{}',
    limits text[] NOT NULL DEFAULT '{}',
    rationale text NOT NULL DEFAULT '',
    passages jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(passages) = 'array'),
    changed_passages text[] NOT NULL DEFAULT '{}',
    withdrawn_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (finding_id, version),
    FOREIGN KEY (finding_id, agent_id) REFERENCES memory.findings (finding_id, agent_id) ON DELETE RESTRICT,
    CHECK (withdrawn_at IS NOT NULL OR (btrim(title) <> '' AND btrim(summary) <> ''))
);

SELECT public.lina_apply_agent_rls('memory.finding_versions');
SELECT public.lina_apply_holder_rls('memory.finding_versions'::regclass);
REVOKE ALL ON memory.finding_versions FROM lina_app;
GRANT SELECT ON memory.finding_versions TO lina_app;

-- Provenance index binding each finding version (and passage id when scoped) to live spans.
CREATE TABLE memory.finding_version_spans (
    finding_id uuid NOT NULL,
    version integer NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    span_id bigint NOT NULL REFERENCES memory.spans (span_id) ON DELETE CASCADE,
    source_id bigint NOT NULL REFERENCES memory.sources (source_id) ON DELETE CASCADE,
    passage_key text NOT NULL DEFAULT '',
    PRIMARY KEY (finding_id, version, span_id, passage_key),
    FOREIGN KEY (finding_id, version) REFERENCES memory.finding_versions (finding_id, version) ON DELETE RESTRICT
);
CREATE INDEX finding_version_spans_span ON memory.finding_version_spans (span_id);
CREATE INDEX finding_version_spans_source ON memory.finding_version_spans (source_id);

SELECT public.lina_apply_agent_rls('memory.finding_version_spans');
SELECT public.lina_apply_holder_rls('memory.finding_version_spans'::regclass);
REVOKE ALL ON memory.finding_version_spans FROM lina_app;
GRANT SELECT ON memory.finding_version_spans TO lina_app;

-- At most one library change proposal per finding. Branch+PR proposals need no card; only a
-- public-repository issue posts free text publicly and waits on an approval-floor card.
CREATE TABLE learning.proposals (
    proposal_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    finding_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('branch_pr', 'public_issue')),
    target_repo text NOT NULL CHECK (btrim(target_repo) <> ''),
    target_path text,
    title text NOT NULL,
    body text NOT NULL,
    repo_is_public boolean NOT NULL DEFAULT false,
    needs_card boolean NOT NULL,
    state text NOT NULL CHECK (state IN ('open', 'awaiting_approval', 'withdrawn')),
    approval_todo_id uuid REFERENCES goals.todos (todo_id) ON DELETE SET NULL,
    evidence_review_ids uuid[] NOT NULL DEFAULT '{}',
    evidence_span_ids bigint[] NOT NULL DEFAULT '{}',
    review_count integer NOT NULL DEFAULT 1 CHECK (review_count >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, finding_id),
    FOREIGN KEY (finding_id, agent_id) REFERENCES memory.findings (finding_id, agent_id) ON DELETE RESTRICT,
    CHECK (needs_card = (kind = 'public_issue' AND repo_is_public)),
    CHECK (state = 'withdrawn' OR btrim(title) <> '')
);
CREATE INDEX learning_proposals_pending_card
    ON learning.proposals (agent_id, proposal_id)
    WHERE needs_card AND state = 'awaiting_approval' AND approval_todo_id IS NULL;

SELECT public.lina_apply_agent_rls('learning.proposals');
REVOKE ALL ON learning.proposals FROM lina_app;
GRANT SELECT ON learning.proposals TO lina_app;

-- Data-only offer proposing a personal finding as an owner custom skill (#524).
-- Only the person registers a custom skill; reviews never create or edit one.
CREATE TABLE learning.custom_skill_offers (
    offer_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    finding_id uuid NOT NULL,
    finding_version integer NOT NULL,
    review_id uuid REFERENCES learning.reviews (review_id) ON DELETE RESTRICT,
    name text NOT NULL,
    summary text NOT NULL,
    state text NOT NULL DEFAULT 'offered' CHECK (state IN ('offered', 'withdrawn')),
    evidence_span_ids bigint[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, finding_id),
    FOREIGN KEY (finding_id, agent_id) REFERENCES memory.findings (finding_id, agent_id) ON DELETE RESTRICT,
    CHECK (state = 'withdrawn' OR btrim(name) <> '')
);

SELECT public.lina_apply_agent_rls('learning.custom_skill_offers');
REVOKE ALL ON learning.custom_skill_offers FROM lina_app;
GRANT SELECT ON learning.custom_skill_offers TO lina_app;

-- Rebuild flat version columns from a passages JSONB array so fields and passages stay consistent.
CREATE FUNCTION memory.rebuild_finding_fields(p_passages jsonb)
RETURNS TABLE (
    summary text,
    when_applies text,
    steps text[],
    checks text[],
    limits text[],
    rationale text
)
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH items AS (
        SELECT item, pos
        FROM jsonb_array_elements(coalesce(p_passages, '[]'::jsonb)) WITH ORDINALITY AS t(item, pos)
        WHERE jsonb_typeof(item) = 'object'
    )
    SELECT
        coalesce((SELECT item->>'text' FROM items WHERE item->>'field' = 'summary' ORDER BY pos LIMIT 1), ''),
        coalesce((SELECT item->>'text' FROM items WHERE item->>'field' = 'when_applies' ORDER BY pos LIMIT 1), ''),
        coalesce((SELECT array_agg(item->>'text' ORDER BY pos) FROM items WHERE item->>'field' = 'step'), '{}'),
        coalesce((SELECT array_agg(item->>'text' ORDER BY pos) FROM items WHERE item->>'field' = 'check'), '{}'),
        coalesce((SELECT array_agg(item->>'text' ORDER BY pos) FROM items WHERE item->>'field' = 'limit'), '{}'),
        coalesce((SELECT item->>'text' FROM items WHERE item->>'field' = 'rationale' ORDER BY pos LIMIT 1), '');
$$;
REVOKE ALL ON FUNCTION memory.rebuild_finding_fields(jsonb) FROM PUBLIC;

-- Filter passages against current agent access and live span digest integrity.
CREATE FUNCTION memory.finding_live_passages(p_passages jsonb) RETURNS jsonb
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]'::jsonb)
    FROM jsonb_array_elements(coalesce(p_passages, '[]'::jsonb)) WITH ORDINALITY AS t(item, pos)
    WHERE jsonb_typeof(item) = 'object'
      AND (
          coalesce(item->>'by', 'review') = 'owner'
          OR (
              jsonb_typeof(item->'span_ids') = 'array'
              AND jsonb_array_length(item->'span_ids') > 0
              AND NOT EXISTS (
                  SELECT 1
                  FROM jsonb_array_elements_text(item->'span_ids') AS sid(raw)
                  LEFT JOIN memory.spans AS sp
                    ON sp.span_id = sid.raw::bigint
                   AND sp.agent_id = public.lina_current_agent()
                  LEFT JOIN LATERAL memory.read_span(sp.span_id) AS chk ON true
                  WHERE sp.span_id IS NULL OR chk.state IS DISTINCT FROM 'ok'
              )
          )
      );
$$;
REVOKE ALL ON FUNCTION memory.finding_live_passages(jsonb) FROM PUBLIC;

-- Compute whether a finding version still meets the active invariants: at least 2 distinct live
-- spans from at least 2 distinct canonical sources, not withdrawn, and non-blank title and summary.
CREATE FUNCTION memory.finding_version_status(
    p_agent_id text,
    p_passages jsonb,
    p_title text,
    p_summary text,
    p_withdrawn boolean
) RETURNS text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN NOT coalesce(p_withdrawn, false)
             AND btrim(coalesce(p_title, '')) <> ''
             AND btrim(coalesce(p_summary, '')) <> ''
             AND count(DISTINCT sp.span_id) >= 2
             AND count(DISTINCT sp.source_key) >= 2
        THEN 'active'
        ELSE 'withdrawn'
    END
    FROM (SELECT 1) AS _
    LEFT JOIN LATERAL (
        SELECT sp.span_id, 'source:' || s.kind || ':' || s.sha256 AS source_key
        FROM jsonb_array_elements(coalesce(p_passages, '[]'::jsonb)) AS item
        CROSS JOIN LATERAL jsonb_array_elements_text(coalesce(item->'span_ids', '[]'::jsonb)) AS sid(raw)
        JOIN memory.spans AS sp ON sp.span_id = sid.raw::bigint AND sp.agent_id = p_agent_id
        JOIN memory.sources AS s ON s.source_id = sp.source_id AND s.agent_id = p_agent_id
        WHERE jsonb_typeof(item) = 'object'
          AND jsonb_typeof(item->'span_ids') = 'array'
    ) AS sp ON true;
$$;
REVOKE ALL ON FUNCTION memory.finding_version_status(text, jsonb, text, text, boolean) FROM PUBLIC;

-- Populate memory.finding_version_spans for every live span referenced in p_passages.
CREATE FUNCTION memory.link_finding_version_spans(
    p_finding_id uuid,
    p_version integer,
    p_agent_id text,
    p_passages jsonb
) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO memory.finding_version_spans (finding_id, version, agent_id, span_id, source_id, passage_key)
    SELECT DISTINCT p_finding_id, p_version, p_agent_id, sp.span_id, sp.source_id, coalesce(item->>'id', '')
    FROM jsonb_array_elements(coalesce(p_passages, '[]'::jsonb)) AS item
    CROSS JOIN LATERAL jsonb_array_elements_text(coalesce(item->'span_ids', '[]'::jsonb)) AS sid(raw)
    JOIN memory.spans AS sp ON sp.span_id = sid.raw::bigint AND sp.agent_id = p_agent_id
    WHERE jsonb_typeof(item) = 'object'
      AND jsonb_typeof(item->'span_ids') = 'array'
    ON CONFLICT DO NOTHING;
$$;
REVOKE ALL ON FUNCTION memory.link_finding_version_spans(uuid, integer, text, jsonb) FROM PUBLIC;

-- Compute passage ids whose text, field, or authorship differs between two passage arrays.
CREATE FUNCTION memory.changed_passage_ids(p_before jsonb, p_after jsonb) RETURNS text[]
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH b AS (
        SELECT item->>'id' AS id, item->>'field' AS field, item->>'text' AS text, coalesce(item->>'by', 'review') AS by_who
        FROM jsonb_array_elements(coalesce(p_before, '[]'::jsonb)) AS item
        WHERE jsonb_typeof(item) = 'object'
    ),
    a AS (
        SELECT item->>'id' AS id, item->>'field' AS field, item->>'text' AS text, coalesce(item->>'by', 'review') AS by_who
        FROM jsonb_array_elements(coalesce(p_after, '[]'::jsonb)) AS item
        WHERE jsonb_typeof(item) = 'object'
    )
    SELECT coalesce(array_agg(DISTINCT id ORDER BY id), '{}')
    FROM (
        SELECT coalesce(a.id, b.id) AS id
        FROM a FULL OUTER JOIN b ON b.id = a.id
        WHERE a.id IS NULL OR b.id IS NULL
           OR a.field IS DISTINCT FROM b.field
           OR a.text IS DISTINCT FROM b.text
           OR a.by_who IS DISTINCT FROM b.by_who
    ) AS diff
    WHERE id IS NOT NULL AND id <> '';
$$;
REVOKE ALL ON FUNCTION memory.changed_passage_ids(jsonb, jsonb) FROM PUBLIC;

-- Save a new finding (v1) or refine an existing one (base_version must equal current_version).
-- A new finding requires at least 2 distinct live spans from at least 2 distinct sources.
CREATE FUNCTION memory.save_finding(
    p_finding_key text,
    p_review_id uuid,
    p_title text,
    p_passages jsonb,
    p_base_version integer DEFAULT NULL
) RETURNS TABLE (outcome text, finding_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_key text := btrim(p_finding_key);
    v_title text := btrim(p_title);
    v_existing memory.findings%ROWTYPE;
    v_old_ver memory.finding_versions%ROWTYPE;
    v_span_ids bigint[];
    v_bad_span bigint;
    v_live_spans integer;
    v_live_sources integer;
    v_fields record;
    v_changed text[];
    v_new_id uuid;
    v_new_ver integer;
BEGIN
    IF v_key = '' OR v_title = '' THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    IF jsonb_typeof(coalesce(p_passages, '[]'::jsonb)) <> 'array' THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT sid.raw::bigint), '{}')
    INTO v_span_ids
    FROM jsonb_array_elements(p_passages) AS item
    CROSS JOIN LATERAL jsonb_array_elements_text(coalesce(item->'span_ids', '[]'::jsonb)) AS sid(raw)
    WHERE jsonb_typeof(item) = 'object'
      AND jsonb_typeof(item->'span_ids') = 'array';

    SELECT sid INTO v_bad_span
    FROM unnest(v_span_ids) AS sid
    LEFT JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    LEFT JOIN LATERAL memory.read_span(sp.span_id) AS chk ON true
    WHERE sp.span_id IS NULL OR chk.state IS DISTINCT FROM 'ok'
    LIMIT 1;
    IF v_bad_span IS NOT NULL THEN
        RETURN QUERY SELECT 'missing_span'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;

    SELECT count(DISTINCT sp.span_id)::integer,
           count(DISTINCT ('source:' || s.kind || ':' || s.sha256))::integer
    INTO v_live_spans, v_live_sources
    FROM unnest(v_span_ids) AS sid
    JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    JOIN memory.sources AS s ON s.source_id = sp.source_id AND s.agent_id = v_agent;

    SELECT * INTO v_existing
    FROM memory.findings AS f
    WHERE f.agent_id = v_agent
      AND f.holder = public.lina_current_person()
      AND f.finding_key = v_key
    FOR UPDATE;

    IF p_base_version IS NULL THEN
        IF FOUND THEN
            RETURN QUERY SELECT 'stale_version'::text, v_existing.finding_id, v_existing.current_version;
            RETURN;
        END IF;
        IF v_live_spans < 2 OR v_live_sources < 2 THEN
            RETURN QUERY SELECT 'insufficient_spans'::text, NULL::uuid, NULL::integer;
            RETURN;
        END IF;
        SELECT * INTO v_fields FROM memory.rebuild_finding_fields(p_passages);
        IF btrim(v_fields.summary) = '' THEN
            RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
            RETURN;
        END IF;
        v_changed := memory.changed_passage_ids('[]'::jsonb, p_passages);
        INSERT INTO memory.findings (agent_id, finding_key, current_version, status)
        VALUES (v_agent, v_key, 1, 'active')
        RETURNING memory.findings.finding_id INTO v_new_id;
        INSERT INTO memory.finding_versions (
            finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
            review_id, author, title, summary, previous_summary, when_applies, steps, checks,
            limits, rationale, passages, changed_passages
        ) VALUES (
            v_new_id, 1, v_agent, NULL, 1, 1, p_review_id, 'review', v_title,
            v_fields.summary, NULL, v_fields.when_applies, v_fields.steps, v_fields.checks,
            v_fields.limits, v_fields.rationale, p_passages, v_changed
        );
        PERFORM memory.link_finding_version_spans(v_new_id, 1, v_agent, p_passages);
        RETURN QUERY SELECT 'saved'::text, v_new_id, 1;
        RETURN;
    END IF;

    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    IF v_existing.current_version <> p_base_version THEN
        RETURN QUERY SELECT 'stale_version'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;
    IF v_live_spans < 2 OR v_live_sources < 2 THEN
        RETURN QUERY SELECT 'insufficient_spans'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;

    SELECT * INTO v_old_ver
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = v_existing.finding_id AND fv.version = v_existing.current_version;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(p_passages);
    IF btrim(v_fields.summary) = '' THEN
        RETURN QUERY SELECT 'invalid'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;
    v_new_ver := v_existing.current_version + 1;
    v_changed := memory.changed_passage_ids(v_old_ver.passages, p_passages);

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages
    ) VALUES (
        v_existing.finding_id, v_new_ver, v_agent, v_existing.current_version, v_new_ver, v_new_ver,
        p_review_id, 'review', v_title, v_fields.summary, v_old_ver.summary, v_fields.when_applies,
        v_fields.steps, v_fields.checks, v_fields.limits, v_fields.rationale, p_passages, v_changed
    );
    PERFORM memory.link_finding_version_spans(v_existing.finding_id, v_new_ver, v_agent, p_passages);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = 'active', updated_at = now()
    WHERE memory.findings.finding_id = v_existing.finding_id;
    RETURN QUERY SELECT 'refined'::text, v_existing.finding_id, v_new_ver;
END $$;
REVOKE ALL ON FUNCTION memory.save_finding(text, uuid, text, jsonb, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.save_finding(text, uuid, text, jsonb, integer) TO lina_app;

-- Owner edit to a single passage of a finding; creates a new version authored by 'owner' so a
-- later revert of that passage detects the conflict while unrelated reverts preserve the edit.
CREATE FUNCTION memory.edit_finding_passage(
    p_finding_id uuid,
    p_base_version integer,
    p_passage_id text,
    p_field text,
    p_new_text text
) RETURNS TABLE (outcome text, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f memory.findings%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_live jsonb;
    v_next jsonb;
    v_found boolean := false;
    v_replacement jsonb;
    v_fields record;
    v_new_ver integer;
    v_status text;
BEGIN
    IF btrim(p_passage_id) = ''
       OR p_field NOT IN ('summary', 'when_applies', 'step', 'check', 'limit', 'rationale')
       OR btrim(p_new_text) = ''
    THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::integer;
        RETURN;
    END IF;
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer;
        RETURN;
    END IF;
    IF v_f.current_version <> p_base_version THEN
        RETURN QUERY SELECT 'stale_version'::text, v_f.current_version;
        RETURN;
    END IF;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version;

    v_live := memory.finding_live_passages(v_curr.passages);
    v_replacement := jsonb_build_object(
        'id', btrim(p_passage_id),
        'field', p_field,
        'text', p_new_text,
        'by', 'owner',
        'span_ids', '[]'::jsonb
    );

    SELECT coalesce(jsonb_agg(
        CASE WHEN item->>'id' = btrim(p_passage_id) THEN v_replacement ELSE item END
        ORDER BY pos
    ), '[]'::jsonb),
    coalesce(bool_or(item->>'id' = btrim(p_passage_id)), false)
    INTO v_next, v_found
    FROM jsonb_array_elements(v_live) WITH ORDINALITY AS t(item, pos);

    IF NOT v_found THEN
        v_next := v_next || jsonb_build_array(v_replacement);
    END IF;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_next);
    v_status := memory.finding_version_status(
        v_agent, v_next, v_curr.title, v_fields.summary, v_curr.withdrawn_at IS NOT NULL
    );
    v_new_ver := v_f.current_version + 1;

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        coalesce(v_curr.title_origin_version, v_curr.version),
        CASE WHEN p_field = 'rationale' THEN v_new_ver ELSE coalesce(v_curr.rationale_origin_version, v_curr.version) END,
        NULL, 'owner', v_curr.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_next, ARRAY[btrim(p_passage_id)],
        CASE WHEN v_status = 'withdrawn' THEN coalesce(v_curr.withdrawn_at, now()) ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_next);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'edited'::text, v_new_ver;
END $$;
REVOKE ALL ON FUNCTION memory.edit_finding_passage(uuid, integer, text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.edit_finding_passage(uuid, integer, text, text, text) TO lina_app;

-- Read a single finding version after checking current agent access and excluding withdrawn spans.
CREATE FUNCTION memory.read_finding_version(p_finding_id uuid, p_version integer)
RETURNS TABLE (
    finding_id uuid,
    version integer,
    author text,
    title text,
    summary text,
    previous_summary text,
    when_applies text,
    steps text[],
    checks text[],
    limits text[],
    rationale text,
    passages jsonb,
    changed_passages text[],
    withdrawn boolean
)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_row memory.finding_versions%ROWTYPE;
    v_prev memory.finding_versions%ROWTYPE;
    v_live jsonb;
    v_prev_live jsonb;
    v_fields record;
    v_prev_sum text := NULL;
    v_title text;
BEGIN
    SELECT fv.* INTO v_row
    FROM memory.finding_versions AS fv
    JOIN memory.findings AS f ON f.finding_id = fv.finding_id AND f.agent_id = fv.agent_id
    WHERE fv.finding_id = p_finding_id
      AND fv.version = p_version
      AND f.agent_id = v_agent
      AND f.holder = ANY (public.lina_current_holders());
    IF NOT FOUND THEN
        RETURN;
    END IF;

    v_live := memory.finding_live_passages(v_row.passages);
    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_live);

    IF v_row.base_version IS NOT NULL THEN
        SELECT fv.* INTO v_prev
        FROM memory.finding_versions AS fv
        WHERE fv.finding_id = p_finding_id AND fv.version = v_row.base_version AND fv.agent_id = v_agent;
        IF FOUND THEN
            v_prev_live := memory.finding_live_passages(v_prev.passages);
            SELECT rf.summary INTO v_prev_sum FROM memory.rebuild_finding_fields(v_prev_live) AS rf;
        END IF;
    END IF;

    v_title := CASE WHEN v_row.withdrawn_at IS NOT NULL THEN '' ELSE v_row.title END;
    RETURN QUERY SELECT
        v_row.finding_id,
        v_row.version,
        v_row.author,
        v_title,
        v_fields.summary,
        v_prev_sum,
        v_fields.when_applies,
        v_fields.steps,
        v_fields.checks,
        v_fields.limits,
        v_fields.rationale,
        v_live,
        v_row.changed_passages,
        (v_row.withdrawn_at IS NOT NULL OR jsonb_array_length(v_live) < jsonb_array_length(v_row.passages));
END $$;
REVOKE ALL ON FUNCTION memory.read_finding_version(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.read_finding_version(uuid, integer) TO lina_app;

-- Compare two versions of a finding under the reader's current access with withdrawn passages excluded.
CREATE FUNCTION memory.diff_finding_versions(
    p_finding_id uuid,
    p_from_version integer,
    p_to_version integer
) RETURNS jsonb
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_from record;
    v_to record;
    v_changes jsonb;
BEGIN
    SELECT * INTO v_from FROM memory.read_finding_version(p_finding_id, p_from_version);
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    SELECT * INTO v_to FROM memory.read_finding_version(p_finding_id, p_to_version);
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;

    SELECT coalesce(jsonb_agg(jsonb_build_object(
        'id', coalesce(t.id, f.id),
        'before', f.item,
        'after', t.item
    ) ORDER BY coalesce(t.id, f.id)), '[]'::jsonb)
    INTO v_changes
    FROM (
        SELECT item->>'id' AS id, item
        FROM jsonb_array_elements(v_from.passages) AS item
    ) AS f
    FULL OUTER JOIN (
        SELECT item->>'id' AS id, item
        FROM jsonb_array_elements(v_to.passages) AS item
    ) AS t ON t.id = f.id
    WHERE f.item->>'text' IS DISTINCT FROM t.item->>'text'
       OR f.item->>'field' IS DISTINCT FROM t.item->>'field'
       OR f.item->>'by' IS DISTINCT FROM t.item->>'by';

    RETURN jsonb_build_object(
        'finding_id', p_finding_id,
        'from_version', p_from_version,
        'to_version', p_to_version,
        'from', jsonb_build_object(
            'title', v_from.title,
            'summary', v_from.summary,
            'when_applies', v_from.when_applies,
            'steps', v_from.steps,
            'checks', v_from.checks,
            'limits', v_from.limits,
            'rationale', v_from.rationale,
            'passages', v_from.passages,
            'withdrawn', v_from.withdrawn
        ),
        'to', jsonb_build_object(
            'title', v_to.title,
            'summary', v_to.summary,
            'when_applies', v_to.when_applies,
            'steps', v_to.steps,
            'checks', v_to.checks,
            'limits', v_to.limits,
            'rationale', v_to.rationale,
            'passages', v_to.passages,
            'withdrawn', v_to.withdrawn
        ),
        'changes', v_changes
    );
END $$;
REVOKE ALL ON FUNCTION memory.diff_finding_versions(uuid, integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.diff_finding_versions(uuid, integer, integer) TO lina_app;

-- Revert only p_passage_id's change introduced in p_from_version against current_version.
-- Reports 'conflict' without changing anything if the inverse edit overlaps a later edit.
CREATE FUNCTION memory.revert_finding_passage(
    p_finding_id uuid,
    p_from_version integer,
    p_passage_id text
) RETURNS TABLE (outcome text, version integer, conflict_passage text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_pid text := btrim(p_passage_id);
    v_f memory.findings%ROWTYPE;
    v_target memory.finding_versions%ROWTYPE;
    v_before memory.finding_versions%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_target_p jsonb;
    v_before_p jsonb;
    v_curr_p jsonb;
    v_live_curr jsonb;
    v_live_before jsonb;
    v_before_pos bigint;
    v_insert_after bigint;
    v_insert_before bigint;
    v_next jsonb;
    v_has_before boolean := false;
    v_fields record;
    v_new_ver integer;
    v_status text;
BEGIN
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer, NULL::text;
        RETURN;
    END IF;
    SELECT * INTO v_target
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = p_from_version AND fv.agent_id = v_agent;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_f.current_version, NULL::text;
        RETURN;
    END IF;
    IF v_target.base_version IS NOT NULL THEN
        SELECT * INTO v_before
        FROM memory.finding_versions AS fv
        WHERE fv.finding_id = p_finding_id AND fv.version = v_target.base_version AND fv.agent_id = v_agent;
        v_has_before := FOUND;
    END IF;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version AND fv.agent_id = v_agent;

    SELECT item INTO v_target_p
    FROM jsonb_array_elements(memory.finding_live_passages(v_target.passages)) AS item
    WHERE item->>'id' = v_pid
    LIMIT 1;
    IF v_has_before THEN
        SELECT item INTO v_before_p
        FROM jsonb_array_elements(memory.finding_live_passages(v_before.passages)) AS item
        WHERE item->>'id' = v_pid
        LIMIT 1;
    END IF;
    v_live_curr := memory.finding_live_passages(v_curr.passages);
    SELECT item INTO v_curr_p
    FROM jsonb_array_elements(v_live_curr) AS item
    WHERE item->>'id' = v_pid
    LIMIT 1;

    IF (v_target_p->>'text' IS NOT DISTINCT FROM v_before_p->>'text')
       AND (v_target_p->>'field' IS NOT DISTINCT FROM v_before_p->>'field')
    THEN
        RETURN QUERY SELECT 'no_change'::text, v_f.current_version, NULL::text;
        RETURN;
    END IF;

    -- Conflict when the current version differs from the reverted version on this passage
    -- (for instance, a later owner edit modified or deleted the same passage).
    IF (v_curr_p->>'text' IS DISTINCT FROM v_target_p->>'text')
       OR (v_curr_p->>'field' IS DISTINCT FROM v_target_p->>'field')
       OR (coalesce(v_curr_p->>'by', 'review') IS DISTINCT FROM coalesce(v_target_p->>'by', 'review'))
    THEN
        RETURN QUERY SELECT 'conflict'::text, v_f.current_version, v_pid;
        RETURN;
    END IF;

    IF v_before_p IS NULL THEN
        SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]'::jsonb)
        INTO v_next
        FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
        WHERE item->>'id' <> v_pid;
    ELSIF EXISTS (SELECT 1 FROM jsonb_array_elements(v_live_curr) AS item WHERE item->>'id' = v_pid) THEN
        SELECT coalesce(jsonb_agg(
            CASE WHEN item->>'id' = v_pid THEN v_before_p ELSE item END
            ORDER BY pos
        ), '[]'::jsonb)
        INTO v_next
        FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos);
    ELSE
        v_live_before := memory.finding_live_passages(v_before.passages);
        SELECT pos INTO v_before_pos
        FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
        WHERE item->>'id' = v_pid
        LIMIT 1;

        SELECT c.pos INTO v_insert_after
        FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
        JOIN jsonb_array_elements(v_live_curr) WITH ORDINALITY AS c(item, pos)
          ON c.item->>'id' = b.item->>'id'
        WHERE b.pos < v_before_pos
        ORDER BY b.pos DESC
        LIMIT 1;

        IF v_insert_after IS NOT NULL THEN
            SELECT coalesce(jsonb_agg(item ORDER BY major, minor), '[]'::jsonb)
            INTO v_next
            FROM (
                SELECT item, pos AS major, 0 AS minor
                FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
                UNION ALL
                SELECT v_before_p, v_insert_after, 1
            ) AS merged;
        ELSE
            SELECT c.pos INTO v_insert_before
            FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
            JOIN jsonb_array_elements(v_live_curr) WITH ORDINALITY AS c(item, pos)
              ON c.item->>'id' = b.item->>'id'
            WHERE b.pos > v_before_pos
            ORDER BY b.pos ASC
            LIMIT 1;

            IF v_insert_before IS NOT NULL THEN
                SELECT coalesce(jsonb_agg(item ORDER BY major, minor), '[]'::jsonb)
                INTO v_next
                FROM (
                    SELECT item, pos AS major, 1 AS minor
                    FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
                    UNION ALL
                    SELECT v_before_p, v_insert_before, 0
                ) AS merged;
            ELSE
                v_next := v_live_curr || jsonb_build_array(v_before_p);
            END IF;
        END IF;
    END IF;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_next);
    -- Pass false instead of v_curr.withdrawn_at so reverting an edit that dropped provenance can
    -- reactivate the finding; source-scrubbed versions already clear v_curr.title to ''.
    v_status := memory.finding_version_status(
        v_agent, v_next, v_curr.title, v_fields.summary, false
    );
    v_new_ver := v_f.current_version + 1;

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        coalesce(v_curr.title_origin_version, v_curr.version),
        CASE
            WHEN v_has_before AND (v_pid = 'rationale' OR coalesce(v_before_p->>'field', v_target_p->>'field') = 'rationale')
            THEN coalesce(v_before.rationale_origin_version, v_before.version)
            ELSE coalesce(v_curr.rationale_origin_version, v_curr.version)
        END,
        NULL, 'revert', v_curr.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_next, ARRAY[v_pid],
        CASE WHEN v_status = 'withdrawn' THEN coalesce(v_curr.withdrawn_at, now()) ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_next);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'reverted'::text, v_new_ver, NULL::text;
END $$;
REVOKE ALL ON FUNCTION memory.revert_finding_passage(uuid, integer, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.revert_finding_passage(uuid, integer, text) TO lina_app;

-- Restore an earlier version as a new version, excluding every withdrawn passage.
CREATE FUNCTION memory.restore_finding_version(p_finding_id uuid, p_target_version integer)
RETURNS TABLE (outcome text, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f memory.findings%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_target record;
    v_fields record;
    v_changed text[];
    v_new_ver integer;
    v_status text;
    v_target_title_origin integer;
    v_target_rationale_origin integer;
BEGIN
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer;
        RETURN;
    END IF;
    SELECT * INTO v_target FROM memory.read_finding_version(p_finding_id, p_target_version);
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_f.current_version;
        RETURN;
    END IF;
    SELECT coalesce(fv.title_origin_version, fv.version),
           coalesce(fv.rationale_origin_version, fv.version)
    INTO v_target_title_origin, v_target_rationale_origin
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = p_target_version AND fv.agent_id = v_agent;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_target.passages);
    v_status := memory.finding_version_status(
        v_agent, v_target.passages, v_target.title, v_fields.summary, v_target.withdrawn
    );
    v_new_ver := v_f.current_version + 1;
    v_changed := memory.changed_passage_ids(v_curr.passages, v_target.passages);

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        v_target_title_origin, v_target_rationale_origin,
        NULL, 'revert', v_target.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_target.passages, v_changed,
        CASE WHEN v_status = 'withdrawn' THEN now() ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_target.passages);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'restored'::text, v_new_ver;
END $$;
REVOKE ALL ON FUNCTION memory.restore_finding_version(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.restore_finding_version(uuid, integer) TO lina_app;

-- Retract and scrub approval-floor cards linked to withdrawn proposals without letting the
-- memory schema write goals.todos directly.
CREATE FUNCTION learning.retract_proposal_cards(p_todo_ids uuid[]) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF coalesce(cardinality(p_todo_ids), 0) = 0 THEN
        RETURN;
    END IF;
    UPDATE goals.todos
    SET state = 'done',
        ended_by = CASE WHEN state = 'open' THEN 'core' ELSE ended_by END,
        answer = CASE WHEN state = 'open' THEN 'withdrawn' ELSE answer END,
        state_at = CASE WHEN state = 'open' THEN now() ELSE state_at END,
        material = '',
        approval = CASE
            WHEN approval IS NULL THEN NULL
            ELSE jsonb_set(
                jsonb_set(approval, '{data,draft}', '{}'::jsonb, false),
                '{data,digest}', '""'::jsonb, false
            )
        END
    WHERE todo_id = ANY(p_todo_ids);
END $$;
REVOKE ALL ON FUNCTION learning.retract_proposal_cards(uuid[]) FROM PUBLIC;

-- Scrub withdrawn passages from finding versions, rebuild derived summary/previous_summary,
-- withdraw findings that drop below 2 distinct sources, and clear affected proposals/offers.
CREATE FUNCTION memory.withdraw_finding_spans() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_rec record;
    v_surviving jsonb;
    v_fields record;
    v_affected_findings uuid[];
    v_deleted_spans bigint[];
    v_fid uuid;
    v_live_sources integer;
    v_retracted_todos uuid[];
BEGIN
    -- Ignore cleanup deletes of provenance links whose backing memory.spans row still exists.
    SELECT coalesce(array_agg(DISTINCT r.finding_id), '{}'),
           coalesce(array_agg(DISTINCT r.span_id), '{}')
    INTO v_affected_findings, v_deleted_spans
    FROM removed AS r
    WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS sp WHERE sp.span_id = r.span_id);

    IF cardinality(v_affected_findings) = 0 THEN
        RETURN NULL;
    END IF;

    FOR v_rec IN
        SELECT fv.finding_id, fv.version, fv.review_id, fv.title, fv.passages,
               array_agg(DISTINCT r.span_id) AS lost_spans,
               array_agg(DISTINCT r.passage_key) AS lost_keys
        FROM removed AS r
        JOIN memory.finding_versions AS fv
          ON fv.finding_id = r.finding_id AND fv.version = r.version
        WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS sp WHERE sp.span_id = r.span_id)
        GROUP BY fv.finding_id, fv.version, fv.review_id, fv.title, fv.passages
        ORDER BY fv.finding_id, fv.version
    LOOP
        SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]'::jsonb)
        INTO v_surviving
        FROM jsonb_array_elements(v_rec.passages) WITH ORDINALITY AS t(item, pos)
        WHERE NOT (
            (item->>'id' = ANY(v_rec.lost_keys))
            OR ('' = ANY(v_rec.lost_keys) AND coalesce(item->>'by', 'review') = 'review')
            OR (
                jsonb_typeof(item->'span_ids') = 'array'
                AND EXISTS (
                    SELECT 1
                    FROM jsonb_array_elements_text(item->'span_ids') AS sid(raw)
                    WHERE sid.raw::bigint = ANY(v_rec.lost_spans)
                )
            )
        );
        SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_surviving);

        UPDATE memory.finding_versions
        SET passages = v_surviving,
            title = '',
            summary = v_fields.summary,
            when_applies = v_fields.when_applies,
            steps = v_fields.steps,
            checks = v_fields.checks,
            limits = v_fields.limits,
            rationale = v_fields.rationale,
            withdrawn_at = coalesce(withdrawn_at, now())
        WHERE finding_id = v_rec.finding_id AND version = v_rec.version;

        -- Scrub titles copied verbatim by later owner edits, reverts, or restores of this version.
        UPDATE memory.finding_versions
        SET title = '',
            withdrawn_at = coalesce(withdrawn_at, now())
        WHERE finding_id = v_rec.finding_id
          AND title_origin_version = v_rec.version
          AND title <> '';

        -- Scrub finding_key (which may be derived from v1's title) when v1 loses a source, so
        -- subsequent review prompts and review rows cannot retain a title-derived secret.
        IF v_rec.version = 1 THEN
            UPDATE memory.findings
            SET finding_key = 'withdrawn:' || finding_id::text,
                updated_at = now()
            WHERE finding_id = v_rec.finding_id
              AND finding_key <> ('withdrawn:' || finding_id::text);

            UPDATE learning.reviews
            SET finding = jsonb_set(
                finding,
                '{finding_key}',
                to_jsonb('withdrawn:' || v_rec.finding_id::text),
                false
            )
            WHERE finding->>'finding_id' = v_rec.finding_id::text
              AND finding ? 'finding_key'
              AND finding->>'finding_key' <> ('withdrawn:' || v_rec.finding_id::text);
        END IF;

        -- Withdraw reviews that produced a scrubbed finding version even when the queueing
        -- learning.evidence rows were unaffected (for example, notebook-backed citations).
        UPDATE learning.reviews
        SET status = 'deferred',
            reason_code = 'evidence_withdrawn',
            rationale = '',
            finding = NULL
        WHERE (
                (v_rec.review_id IS NOT NULL AND review_id = v_rec.review_id)
                OR (
                    finding->>'finding_id' = v_rec.finding_id::text
                    AND finding->>'version' = v_rec.version::text
                )
              )
          AND (
                status <> 'deferred'
                OR reason_code <> 'evidence_withdrawn'
                OR rationale <> ''
                OR finding IS NOT NULL
              );

        -- Drop provenance rows belonging to scrubbed passages so surviving links to other
        -- sources cannot keep an emptied finding active or its proposal open.
        DELETE FROM memory.finding_version_spans AS fvs
        WHERE fvs.finding_id = v_rec.finding_id
          AND fvs.version = v_rec.version
          AND NOT EXISTS (
              SELECT 1
              FROM jsonb_array_elements(v_surviving) AS kept
              WHERE coalesce(kept->>'id', '') = fvs.passage_key
          );

        UPDATE memory.finding_versions
        SET previous_summary = v_fields.summary
        WHERE finding_id = v_rec.finding_id AND base_version = v_rec.version;
    END LOOP;

    FOREACH v_fid IN ARRAY v_affected_findings LOOP
        SELECT count(DISTINCT ('source:' || s.kind || ':' || s.sha256))::integer
        INTO v_live_sources
        FROM memory.findings AS f
        JOIN memory.finding_version_spans AS fvs
          ON fvs.finding_id = f.finding_id AND fvs.version = f.current_version
        JOIN memory.sources AS s
          ON s.source_id = fvs.source_id AND s.agent_id = fvs.agent_id
        WHERE f.finding_id = v_fid;

        IF coalesce(v_live_sources, 0) < 2 THEN
            UPDATE memory.findings
            SET status = 'withdrawn', updated_at = now()
            WHERE finding_id = v_fid;

            WITH retracted AS (
                UPDATE learning.proposals
                SET state = 'withdrawn',
                    title = '',
                    body = '',
                    evidence_span_ids = '{}',
                    updated_at = now()
                WHERE finding_id = v_fid
                RETURNING approval_todo_id
            )
            SELECT coalesce(array_agg(approval_todo_id) FILTER (WHERE approval_todo_id IS NOT NULL), '{}')
            INTO v_retracted_todos
            FROM retracted;

            PERFORM learning.retract_proposal_cards(v_retracted_todos);

            UPDATE learning.custom_skill_offers
            SET state = 'withdrawn', name = '', summary = '', evidence_span_ids = '{}'
            WHERE finding_id = v_fid;
        ELSE
            -- Withdraw and scrub any proposal or custom-skill offer citing a deleted span even
            -- when the finding itself keeps two other sources, because free text may carry the
            -- removed passage.
            WITH retracted AS (
                UPDATE learning.proposals AS lp
                SET state = 'withdrawn',
                    title = '',
                    body = '',
                    evidence_span_ids = '{}',
                    updated_at = now()
                WHERE lp.finding_id = v_fid AND lp.evidence_span_ids && v_deleted_spans
                RETURNING lp.approval_todo_id
            )
            SELECT coalesce(array_agg(approval_todo_id) FILTER (WHERE approval_todo_id IS NOT NULL), '{}')
            INTO v_retracted_todos
            FROM retracted;

            PERFORM learning.retract_proposal_cards(v_retracted_todos);

            UPDATE learning.custom_skill_offers
            SET state = 'withdrawn', name = '', summary = '', evidence_span_ids = '{}'
            WHERE finding_id = v_fid AND evidence_span_ids && v_deleted_spans;
        END IF;

        -- Strip any legacy copied previous_summary from review rows referencing this finding.
        UPDATE learning.reviews
        SET finding = finding - 'previous_summary'
        WHERE finding->>'finding_id' = v_fid::text
          AND finding ? 'previous_summary';
    END LOOP;

    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_finding_spans() FROM PUBLIC;
CREATE TRIGGER withdraw_finding_spans AFTER DELETE ON memory.finding_version_spans
    REFERENCING OLD TABLE AS removed FOR EACH STATEMENT
    EXECUTE FUNCTION memory.withdraw_finding_spans();

-- Apply refined knowledge (not instructions) directly to a shared database-only Brain page.
-- Never overwrites owner-authored Brain files, marked person files, agent pages, or owner lines.
CREATE FUNCTION memory.apply_learned_knowledge(
    p_page_slug text,
    p_at date,
    p_text text,
    p_spans bigint[],
    p_replaces bigint DEFAULT NULL,
    p_compiled text DEFAULT NULL
) RETURNS TABLE (outcome text, line_id bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_page memory.pages%ROWTYPE;
    v_prior memory.lines%ROWTYPE;
    v_live_spans integer;
    v_live_sources integer;
    v_bad_span bigint;
    v_line_id bigint;
BEGIN
    SELECT * INTO v_page
    FROM memory.pages AS p
    WHERE p.slug = p_page_slug AND p.agent_id = '*'
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_page'::text, NULL::bigint;
        RETURN;
    END IF;
    IF v_page.path IS NOT NULL THEN
        RETURN QUERY SELECT 'owner_file'::text, NULL::bigint;
        RETURN;
    END IF;
    IF v_page.type = 'agent' THEN
        RETURN QUERY SELECT 'agent_page'::text, NULL::bigint;
        RETURN;
    END IF;
    IF NOT memory.refinement_can_compile(v_page.page_id) THEN
        RETURN QUERY SELECT 'owner_file'::text, NULL::bigint;
        RETURN;
    END IF;
    IF btrim(p_text) = '' THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::bigint;
        RETURN;
    END IF;

    SELECT sid INTO v_bad_span
    FROM unnest(coalesce(p_spans, '{}')) AS sid
    LEFT JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    LEFT JOIN LATERAL memory.read_span(sp.span_id) AS chk ON true
    WHERE sp.span_id IS NULL OR chk.state IS DISTINCT FROM 'ok'
    LIMIT 1;
    IF v_bad_span IS NOT NULL THEN
        RETURN QUERY SELECT 'missing_span'::text, NULL::bigint;
        RETURN;
    END IF;

    SELECT count(DISTINCT sp.span_id)::integer,
           count(DISTINCT ('source:' || s.kind || ':' || s.sha256))::integer
    INTO v_live_spans, v_live_sources
    FROM unnest(coalesce(p_spans, '{}')) AS sid
    JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    JOIN memory.sources AS s ON s.source_id = sp.source_id AND s.agent_id = v_agent;
    IF v_live_spans < 2 OR v_live_sources < 2 THEN
        RETURN QUERY SELECT 'insufficient_spans'::text, NULL::bigint;
        RETURN;
    END IF;

    IF p_replaces IS NOT NULL THEN
        SELECT * INTO v_prior
        FROM memory.lines AS l
        WHERE l.line_id = p_replaces AND l.agent_id = '*' AND l.page_slug = p_page_slug
        FOR UPDATE;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'missing_line'::text, NULL::bigint;
            RETURN;
        END IF;
        IF v_prior.grade = 'owner' OR v_prior.in_file THEN
            INSERT INTO memory.line_events (line_id, kind, reason, before)
            VALUES (v_prior.line_id, 'refused', 'owner_line', left(v_prior.text, 300));
            RETURN QUERY SELECT 'owner_line'::text, v_prior.line_id;
            RETURN;
        END IF;
    END IF;

    INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text, use_state, in_file)
    VALUES ('*', p_page_slug, NULL, p_at, 'agent', btrim(p_text), 'used', false)
    RETURNING memory.lines.line_id INTO v_line_id;

    INSERT INTO memory.line_sources (line_id, message_id, agent_id, seen, span_id)
    SELECT DISTINCT v_line_id, s.message_id, '*', p_at, sp.span_id
    FROM unnest(p_spans) AS sid
    JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    JOIN memory.sources AS s ON s.source_id = sp.source_id
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.line_events (line_id, kind, after)
    VALUES (v_line_id, 'added', left(btrim(p_text), 300));

    IF p_replaces IS NOT NULL AND v_prior.state IN ('current', 'contested') THEN
        UPDATE memory.lines
        SET state = 'replaced', replaced_by = v_line_id, contested_with = NULL
        WHERE memory.lines.line_id = v_prior.line_id;
        -- Reconcile any surviving contested partner just like memory.write_line does so it is not
        -- stranded pointing at a replaced line and omitted from Refinements publication.
        UPDATE memory.lines AS l
        SET state = CASE
                WHEN EXISTS (
                    SELECT 1 FROM memory.lines AS o
                    WHERE o.line_id <> l.line_id AND o.line_id <> v_prior.line_id
                        AND o.state = 'contested'
                        AND (o.contested_with = l.line_id
                             OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                 AND o.page_slug = l.page_slug
                                 AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                 AND o.at = l.at))
                ) THEN 'contested'
                ELSE 'current'
            END,
            contested_with = (
                SELECT o.line_id FROM memory.lines AS o
                WHERE o.line_id <> l.line_id AND o.line_id <> v_prior.line_id
                    AND o.state = 'contested'
                    AND (o.contested_with = l.line_id
                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                             AND o.page_slug = l.page_slug
                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                             AND o.at = l.at))
                ORDER BY o.line_id LIMIT 1
            )
        WHERE l.state = 'contested'
            AND (l.line_id = v_prior.contested_with OR l.contested_with = v_prior.line_id);
        INSERT INTO memory.line_events (line_id, kind, before)
        VALUES (v_prior.line_id, 'replaced', left(v_prior.text, 300));
        IF p_compiled IS NULL THEN
            PERFORM memory.stale_compiled(v_prior.page_slug);
        END IF;
    END IF;

    IF p_compiled IS NOT NULL THEN
        PERFORM memory.set_compiled(p_page_slug, p_compiled);
    END IF;

    RETURN QUERY SELECT 'applied'::text, v_line_id;
END $$;
REVOKE ALL ON FUNCTION memory.apply_learned_knowledge(text, date, text, bigint[], bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.apply_learned_knowledge(text, date, text, bigint[], bigint, text) TO lina_app;

-- Create or update the single library proposal for a finding. A second review adds its evidence
-- to the existing proposal and never creates a second row.
CREATE FUNCTION learning.upsert_proposal(
    p_finding_id uuid,
    p_kind text,
    p_target_repo text,
    p_target_path text,
    p_repo_is_public boolean,
    p_title text,
    p_body text,
    p_review_id uuid,
    p_span_ids bigint[]
) RETURNS TABLE (proposal_id uuid, created boolean, needs_card boolean, state text, review_count integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_existing learning.proposals%ROWTYPE;
    v_needs_card boolean := (p_kind = 'public_issue' AND coalesce(p_repo_is_public, false));
    v_state text := CASE WHEN v_needs_card THEN 'awaiting_approval' ELSE 'open' END;
    v_new_id uuid;
    v_new_reviews uuid[];
    v_new_spans bigint[];
    v_new_body text;
BEGIN
    IF p_kind NOT IN ('branch_pr', 'public_issue') OR btrim(p_target_repo) = '' OR btrim(p_title) = '' THEN
        RAISE EXCEPTION 'invalid library proposal arguments' USING ERRCODE = 'check_violation';
    END IF;
    IF NOT EXISTS (SELECT 1 FROM memory.findings AS f WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()) THEN
        RAISE EXCEPTION 'finding % is not one of the caller''s', p_finding_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    SELECT * INTO v_existing
    FROM learning.proposals AS lp
    WHERE lp.agent_id = v_agent AND lp.finding_id = p_finding_id
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO learning.proposals (
            agent_id, finding_id, kind, target_repo, target_path, title, body,
            repo_is_public, needs_card, state, evidence_review_ids, evidence_span_ids, review_count
        ) VALUES (
            v_agent, p_finding_id, p_kind, btrim(p_target_repo), nullif(btrim(p_target_path), ''),
            btrim(p_title), p_body, coalesce(p_repo_is_public, false), v_needs_card, v_state,
            ARRAY[p_review_id], coalesce(p_span_ids, '{}'), 1
        )
        RETURNING learning.proposals.proposal_id INTO v_new_id;
        RETURN QUERY SELECT v_new_id, true, v_needs_card, v_state, 1;
        RETURN;
    END IF;

    IF p_review_id = ANY(v_existing.evidence_review_ids) THEN
        RETURN QUERY SELECT v_existing.proposal_id, false, v_existing.needs_card, v_existing.state, v_existing.review_count;
        RETURN;
    END IF;

    v_new_reviews := v_existing.evidence_review_ids || p_review_id;
    SELECT coalesce(array_agg(DISTINCT s ORDER BY s), '{}')
    INTO v_new_spans
    FROM unnest(v_existing.evidence_span_ids || coalesce(p_span_ids, '{}')) AS s;
    v_new_body := CASE
        WHEN btrim(p_body) = '' THEN v_existing.body
        WHEN btrim(v_existing.body) = '' THEN p_body
        ELSE v_existing.body || E'\n\n---\n\n' || p_body
    END;

    UPDATE learning.proposals
    SET body = v_new_body,
        evidence_review_ids = v_new_reviews,
        evidence_span_ids = v_new_spans,
        review_count = v_existing.review_count + 1,
        updated_at = now()
    WHERE learning.proposals.proposal_id = v_existing.proposal_id;

    RETURN QUERY SELECT v_existing.proposal_id, false, v_existing.needs_card, v_existing.state, v_existing.review_count + 1;
END $$;
REVOKE ALL ON FUNCTION learning.upsert_proposal(uuid, text, text, text, boolean, text, text, uuid, bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.upsert_proposal(uuid, text, text, text, boolean, text, text, uuid, bigint[]) TO lina_app;

-- List agents with public-issue proposals waiting for an approval-floor card.
CREATE FUNCTION learning.agents_with_pending_proposals()
RETURNS SETOF text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT DISTINCT p.agent_id
    FROM learning.proposals AS p
    WHERE p.needs_card
      AND p.state = 'awaiting_approval'
      AND p.approval_todo_id IS NULL
    ORDER BY p.agent_id;
$$;
REVOKE ALL ON FUNCTION learning.agents_with_pending_proposals() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.agents_with_pending_proposals() TO lina_app;

-- List public-issue proposals waiting for an approval-floor card in the current agent scope.
CREATE FUNCTION learning.pending_public_proposals()
RETURNS TABLE (
    proposal_id uuid,
    finding_id uuid,
    target_repo text,
    title text,
    body text
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p.proposal_id, p.finding_id, p.target_repo, p.title, p.body
    FROM learning.proposals AS p
    WHERE p.agent_id = public.lina_current_agent()
      AND p.needs_card
      AND p.state = 'awaiting_approval'
      AND p.approval_todo_id IS NULL
    ORDER BY p.created_at, p.proposal_id;
$$;
REVOKE ALL ON FUNCTION learning.pending_public_proposals() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.pending_public_proposals() TO lina_app;

-- Lock and re-read one pending public-issue proposal inside the card-creation transaction so
-- concurrent source withdrawal cannot race between listing pending proposals and opening a card.
CREATE FUNCTION learning.lock_pending_public_proposal(p_proposal_id uuid)
RETURNS TABLE (
    proposal_id uuid,
    finding_id uuid,
    target_repo text,
    title text,
    body text
)
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p.proposal_id, p.finding_id, p.target_repo, p.title, p.body
    FROM learning.proposals AS p
    WHERE p.proposal_id = p_proposal_id
      AND p.agent_id = public.lina_current_agent()
      AND p.needs_card
      AND p.state = 'awaiting_approval'
      AND p.approval_todo_id IS NULL
    FOR UPDATE OF p;
$$;
REVOKE ALL ON FUNCTION learning.lock_pending_public_proposal(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.lock_pending_public_proposal(uuid) TO lina_app;

-- Link an opened approval-floor to-do card to a pending public-issue proposal.
CREATE FUNCTION learning.attach_proposal_card(p_proposal_id uuid, p_todo_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE learning.proposals
    SET approval_todo_id = p_todo_id, updated_at = now()
    WHERE proposal_id = p_proposal_id
      AND agent_id = public.lina_current_agent()
      AND needs_card
      AND state = 'awaiting_approval'
      AND approval_todo_id IS NULL;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION learning.attach_proposal_card(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.attach_proposal_card(uuid, uuid) TO lina_app;

-- Record a data-only offer of a finding as an owner custom skill (#524).
CREATE FUNCTION learning.offer_custom_skill(
    p_finding_id uuid,
    p_finding_version integer,
    p_review_id uuid,
    p_name text,
    p_summary text
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_spans bigint[];
    v_id uuid;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM memory.findings AS f WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()) THEN
        RAISE EXCEPTION 'finding % is not one of the caller''s', p_finding_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT coalesce(array_agg(DISTINCT fvs.span_id ORDER BY fvs.span_id), '{}')
    INTO v_spans
    FROM memory.finding_version_spans AS fvs
    WHERE fvs.finding_id = p_finding_id
      AND fvs.version = p_finding_version
      AND fvs.agent_id = v_agent;
    INSERT INTO learning.custom_skill_offers (agent_id, finding_id, finding_version, review_id, name, summary, state, evidence_span_ids)
    VALUES (v_agent, p_finding_id, p_finding_version, p_review_id, btrim(p_name), p_summary, 'offered', v_spans)
    ON CONFLICT (agent_id, finding_id) DO UPDATE
    SET finding_version = excluded.finding_version,
        review_id = excluded.review_id,
        name = excluded.name,
        summary = excluded.summary,
        state = 'offered',
        evidence_span_ids = excluded.evidence_span_ids
    RETURNING offer_id INTO v_id;
    RETURN v_id;
END $$;
REVOKE ALL ON FUNCTION learning.offer_custom_skill(uuid, integer, uuid, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.offer_custom_skill(uuid, integer, uuid, text, text) TO lina_app;

-- Resolve live readable spans attached to unshown learning evidence rows (via span_ids or line_id).
CREATE FUNCTION learning.evidence_spans_for(p_evidence_ids bigint[])
RETURNS TABLE (
    evidence_id bigint,
    span_id bigint,
    source_id bigint,
    source_key text,
    passage text
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH candidates AS (
        SELECT e.evidence_id, sid.span_id
        FROM learning.evidence AS e
        CROSS JOIN LATERAL unnest(e.span_ids) AS sid(span_id)
        WHERE e.agent_id = public.lina_current_agent()
          AND e.evidence_id = ANY(p_evidence_ids)
        UNION
        SELECT e.evidence_id, ls.span_id
        FROM learning.evidence AS e
        JOIN memory.line_sources AS ls ON ls.line_id = e.line_id
        WHERE e.agent_id = public.lina_current_agent()
          AND e.evidence_id = ANY(p_evidence_ids)
          AND e.line_id IS NOT NULL
          AND ls.span_id IS NOT NULL
    )
    SELECT c.evidence_id, sp.span_id, sp.source_id,
           'source:' || s.kind || ':' || s.sha256 AS source_key,
           chk.text AS passage
    FROM candidates AS c
    JOIN memory.spans AS sp ON sp.span_id = c.span_id AND sp.agent_id = public.lina_current_agent()
    JOIN memory.sources AS s ON s.source_id = sp.source_id AND s.agent_id = public.lina_current_agent()
    CROSS JOIN LATERAL memory.read_span(sp.span_id) AS chk
    WHERE chk.state = 'ok'
    ORDER BY c.evidence_id, sp.span_id;
$$;
REVOKE ALL ON FUNCTION learning.evidence_spans_for(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.evidence_spans_for(bigint[]) TO lina_app;

-- Return kept, matching notebook evidence for the supplied sessions in the current agent scope.
-- Excludes dropped, open/reopened, unmatched, forgotten, tampered, and inaccessible rows.
CREATE FUNCTION learning.kept_notebook_for_sessions(p_session_ids text[])
RETURNS TABLE (
    entry_id uuid,
    idea text,
    expected text,
    session_id text,
    source_id bigint,
    source_key text,
    span_id bigint,
    measured text
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT n.id, n.idea, n.expected, t.conversation_id::text, ne.source_id,
           'source:' || s.kind || ':' || s.sha256, ne.span_id, ne.measured
    FROM memory.notebook_entries AS n
    JOIN memory.notebook_evidence AS ne ON ne.entry_id = n.id
    JOIN memory.sources AS s ON s.source_id = ne.source_id AND s.agent_id = public.lina_current_agent()
    JOIN talk.turns AS t ON t.turn_id = ne.turn_id AND t.agent_id = public.lina_current_agent()
    WHERE n.agent = public.lina_current_agent()
      AND n.verdict = 'kept'
      AND ne.matches
      AND t.conversation_id::text = ANY(p_session_ids)
    ORDER BY n.id, ne.span_id;
$$;
REVOKE ALL ON FUNCTION learning.kept_notebook_for_sessions(text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.kept_notebook_for_sessions(text[]) TO lina_app;

-- Persist exact memory.spans shown to a review (including notebook spans) so withdrawing any
-- shown span clears the review regardless of outcome or queueing evidence rows.
CREATE FUNCTION learning.record_review_spans(p_review_id uuid, p_span_ids bigint[])
RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_count integer;
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM learning.reviews AS r
        WHERE r.review_id = p_review_id AND r.agent_id = v_agent
    ) THEN
        RAISE EXCEPTION 'review % is not one of the caller''s', p_review_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO learning.review_spans (review_id, agent_id, span_id)
    SELECT DISTINCT p_review_id, v_agent, sp.span_id
    FROM unnest(coalesce(p_span_ids, '{}')) AS sid(span_id)
    JOIN memory.spans AS sp ON sp.span_id = sid.span_id AND sp.agent_id = v_agent
    ON CONFLICT DO NOTHING;
    GET DIAGNOSTICS v_count = ROW_COUNT;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION learning.record_review_spans(uuid, bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.record_review_spans(uuid, bigint[]) TO lina_app;

-- Withdraw learning reviews (deferred, kept, refined, or in-flight) when any shown span disappears.
CREATE FUNCTION learning.withdraw_review_spans() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_reviews uuid[];
BEGIN
    SELECT coalesce(array_agg(DISTINCT review_id), '{}') INTO v_reviews FROM removed;
    IF cardinality(v_reviews) = 0 THEN
        RETURN NULL;
    END IF;
    UPDATE learning.reviews
    SET status = 'deferred',
        reason_code = 'evidence_withdrawn',
        rationale = '',
        finding = NULL
    WHERE review_id = ANY(v_reviews)
      AND (
          status <> 'deferred'
          OR reason_code <> 'evidence_withdrawn'
          OR rationale <> ''
          OR finding IS NOT NULL
      );

    -- Scrub rationale copies persisted into finding versions (and descendants that inherited
    -- them) when the producing review is withdrawn via a shown-input dependency.
    WITH scrubbed_roots AS (
        SELECT fv.finding_id, fv.version
        FROM memory.finding_versions AS fv
        WHERE fv.review_id = ANY(v_reviews)
    ),
    scrubbed AS (
        UPDATE memory.finding_versions AS fv
        SET passages = coalesce((
                SELECT jsonb_agg(item ORDER BY pos)
                FROM jsonb_array_elements(fv.passages) WITH ORDINALITY AS t(item, pos)
                WHERE coalesce(item->>'field', '') <> 'rationale'
            ), '[]'::jsonb),
            rationale = ''
        WHERE (
                fv.review_id = ANY(v_reviews)
                OR EXISTS (
                    SELECT 1 FROM scrubbed_roots AS sr
                    WHERE sr.finding_id = fv.finding_id
                      AND fv.rationale_origin_version = sr.version
                )
              )
          AND (
                fv.rationale <> ''
                OR EXISTS (
                    SELECT 1
                    FROM jsonb_array_elements(fv.passages) AS item
                    WHERE item->>'field' = 'rationale'
                )
              )
        RETURNING fv.finding_id, fv.version, fv.passages
    )
    DELETE FROM memory.finding_version_spans AS fvs
    USING scrubbed AS sc
    WHERE fvs.finding_id = sc.finding_id
      AND fvs.version = sc.version
      AND fvs.passage_key <> ''
      AND NOT EXISTS (
          SELECT 1
          FROM jsonb_array_elements(sc.passages) AS kept
          WHERE coalesce(kept->>'id', '') = fvs.passage_key
      );

    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION learning.withdraw_review_spans() FROM PUBLIC;
CREATE TRIGGER withdraw_review_spans AFTER DELETE ON learning.review_spans
    REFERENCING OLD TABLE AS removed FOR EACH STATEMENT
    EXECUTE FUNCTION learning.withdraw_review_spans();

-- Withdraw learning evidence rows that explicitly reference a deleted span (triggers withdraw_reviews).
CREATE FUNCTION learning.withdraw_span_evidence() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ids bigint[];
BEGIN
    SELECT coalesce(array_agg(DISTINCT span_id), '{}') INTO v_ids FROM gone;
    IF cardinality(v_ids) = 0 THEN
        RETURN NULL;
    END IF;
    DELETE FROM learning.evidence AS e
    WHERE e.span_ids && v_ids;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION learning.withdraw_span_evidence() FROM PUBLIC;
CREATE TRIGGER withdraw_span_evidence AFTER DELETE ON memory.spans
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT
    EXECUTE FUNCTION learning.withdraw_span_evidence();

-- Update learning.on_goal_end to also record exact span_ids from memory.reads alongside sources.
CREATE OR REPLACE FUNCTION learning.on_goal_end() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_sources text[];
    v_span_ids bigint[];
    v_subjects text[];
    v_summary text;
    v_event_key text;
BEGIN
    SELECT coalesce(array_agg(DISTINCT src ORDER BY src), '{}')
    INTO v_sources
    FROM (
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.sources AS s
        JOIN talk.turns AS t USING (turn_id, agent_id)
        WHERE t.conversation_id = NEW.conversation_id
          AND s.agent_id = NEW.agent
        UNION
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.reads AS r
        JOIN memory.spans AS p ON p.span_id = r.span_id
        JOIN memory.sources AS s USING (source_id)
        WHERE r.agent_id = NEW.agent
          AND r.span_id IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
        UNION
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.reads AS r
        CROSS JOIN LATERAL unnest(r.line_spans) AS sp(span_id)
        JOIN memory.spans AS p ON p.span_id = sp.span_id
        JOIN memory.sources AS s USING (source_id)
        WHERE r.agent_id = NEW.agent
          AND r.line_spans IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
    ) AS cited
    WHERE src IS NOT NULL AND btrim(src) <> '';

    IF cardinality(v_sources) = 0 THEN
        RETURN NEW;
    END IF;

    SELECT coalesce(array_agg(DISTINCT sp_id ORDER BY sp_id), '{}')
    INTO v_span_ids
    FROM (
        SELECT r.span_id AS sp_id
        FROM memory.reads AS r
        WHERE r.agent_id = NEW.agent
          AND r.span_id IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
        UNION
        SELECT sp.span_id AS sp_id
        FROM memory.reads AS r
        CROSS JOIN LATERAL unnest(r.line_spans) AS sp(span_id)
        WHERE r.agent_id = NEW.agent
          AND r.line_spans IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
    ) AS spans
    WHERE sp_id IS NOT NULL;

    SELECT coalesce(array_agg(DISTINCT subj ORDER BY subj), '{}')
    INTO v_subjects
    FROM (
        SELECT lower(btrim(l.page_slug)) AS subj
        FROM memory.reads AS r
        JOIN memory.lines AS l USING (line_id)
        WHERE r.agent_id = NEW.agent
          AND r.line_id IS NOT NULL
          AND l.page_slug IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
        UNION
        SELECT 'area:' || lower(btrim(NEW.area)) AS subj
        WHERE NEW.area IS NOT NULL AND btrim(NEW.area) <> ''
    ) AS raw_subjects
    WHERE subj IS NOT NULL AND btrim(subj) <> '';

    IF cardinality(v_subjects) = 0 THEN
        v_subjects := ARRAY['goal:' || lower(btrim(NEW.title))];
    END IF;

    v_summary := format(
        'Goal %s ended (%s%s)%s',
        NEW.title,
        NEW.state,
        CASE WHEN NEW.state_why IS NOT NULL AND btrim(NEW.state_why) <> '' THEN ': ' || NEW.state_why ELSE '' END,
        CASE WHEN NEW.line IS NOT NULL AND btrim(NEW.line) <> '' THEN ' - ' || NEW.line ELSE '' END
    );
    v_event_key := 'goal:' || NEW.goal_id::text || ':' || floor(extract(epoch FROM NEW.state_at))::bigint::text;

    INSERT INTO learning.evidence (agent_id, kind, event_key, session_id, sources, subjects, summary, goal_id, span_ids)
    VALUES (NEW.agent, 'goal_end', v_event_key, NEW.conversation_id::text, v_sources, v_subjects, v_summary, NEW.goal_id, v_span_ids)
    ON CONFLICT (agent_id, event_key) DO NOTHING;

    PERFORM learning.queue_if_ready(NEW.agent);
    RETURN NEW;
END $$;
