-- Agent-maintained versioned skills separate from official library files, user-owned skills (#655),
-- and personal work kit review (#1183), with immutable effective-revision run records and
-- provenance-bearing selective copy on explicit area transfer (lina#2214).
-- PG 15 compatible; zero existing rows removed or rewritten.
-- Rollback: DROP TRIGGER run_skill_revisions_immutable ON goals.run_skill_revisions;
--   DROP TRIGGER agent_skill_rollbacks_immutable ON goals.agent_skill_rollbacks;
--   DROP TRIGGER agent_skill_versions_immutable ON goals.agent_skill_versions;
--   DROP FUNCTION goals.transfer_agent_skills(text, text, text, text, uuid[]),
--   goals.record_run_skill_revisions(uuid, jsonb),
--   goals.rollback_agent_skill(uuid, integer, text),
--   goals.reject_agent_skill_revision(uuid),
--   goals.promote_agent_skill_revision(uuid),
--   goals.record_agent_skill_check(uuid, text, jsonb),
--   goals.draft_agent_skill_revision(uuid, integer, text, jsonb, text, jsonb, uuid),
--   goals.create_agent_skill(text, text, jsonb, uuid, text),
--   goals.forbid_agent_skill_mutation(),
--   goals.valid_skill_sources(text[]),
--   world.transfer_agents_eligible(text, text, text, text);
--   ALTER TABLE goals.agent_skills DROP CONSTRAINT agent_skills_active_version_fk;
--   DROP TABLE goals.run_skill_revisions, goals.agent_skill_rollbacks,
--   goals.agent_skill_revisions, goals.agent_skill_versions, goals.agent_skills;

CREATE FUNCTION goals.valid_skill_sources(p_sources text[]) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT NOT EXISTS (
        SELECT 1
        FROM unnest(coalesce(p_sources, '{}'::text[])) AS s
        WHERE s IS NULL OR s NOT IN ('private_kit', 'official', 'user', 'agent')
    );
$$;
REVOKE ALL ON FUNCTION goals.valid_skill_sources(text[]) FROM PUBLIC;

-- Agent-scoped identity and active version pointer for agent-maintained methods.
-- Official toolbox/skills files, user-owned skills (#655), and goals.private_kits (#1183) stay separate.
CREATE TABLE goals.agent_skills (
    skill_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    name text NOT NULL CHECK (name ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'),
    active_version integer NOT NULL DEFAULT 1 CHECK (active_version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, name),
    UNIQUE (skill_id, agent_id)
);

SELECT public.lina_apply_agent_rls('goals.agent_skills');
REVOKE ALL ON goals.agent_skills FROM PUBLIC, lina_app;
GRANT SELECT ON goals.agent_skills TO lina_app;

-- Immutable version snapshots in the library skill file format (SKILL.md + relative files).
-- Secret values, credentials, and grants are rejected before insertion and never copied on transfer.
CREATE TABLE goals.agent_skill_versions (
    skill_id uuid NOT NULL,
    version integer NOT NULL CHECK (version >= 1),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    content_hash text NOT NULL CHECK (content_hash ~ '^[0-9a-f]{64}$'),
    files jsonb NOT NULL CHECK (jsonb_typeof(files) = 'array'),
    origin text NOT NULL CHECK (origin IN ('created', 'revision_promoted', 'transferred_copy')),
    parent_version integer CHECK (parent_version IS NULL OR (parent_version >= 1 AND parent_version < version)),
    source_revision_id uuid,
    source_run_id uuid REFERENCES goals.runs (run_id),
    source_agent_id text,
    source_skill_id uuid,
    source_version integer CHECK (source_version IS NULL OR source_version >= 1),
    source_content_hash text CHECK (source_content_hash IS NULL OR source_content_hash ~ '^[0-9a-f]{64}$'),
    transfer_area text,
    transfer_scope text,
    note text NOT NULL DEFAULT '',
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (skill_id, version),
    UNIQUE (skill_id, version, content_hash),
    FOREIGN KEY (skill_id, agent_id) REFERENCES goals.agent_skills (skill_id, agent_id),
    CHECK (
        (origin = 'created'
            AND version = 1
            AND parent_version IS NULL
            AND source_revision_id IS NULL
            AND source_agent_id IS NULL
            AND source_skill_id IS NULL
            AND source_version IS NULL
            AND source_content_hash IS NULL
            AND transfer_area IS NULL
            AND transfer_scope IS NULL)
        OR (origin = 'revision_promoted'
            AND version >= 2
            AND parent_version IS NOT NULL
            AND source_revision_id IS NOT NULL
            AND source_agent_id IS NULL
            AND source_skill_id IS NULL
            AND source_version IS NULL
            AND source_content_hash IS NULL
            AND transfer_area IS NULL
            AND transfer_scope IS NULL)
        OR (origin = 'transferred_copy'
            AND version = 1
            AND parent_version IS NULL
            AND source_revision_id IS NULL
            AND source_run_id IS NULL
            AND source_agent_id IS NOT NULL
            AND btrim(source_agent_id) <> ''
            AND source_agent_id <> agent_id
            AND source_skill_id IS NOT NULL
            AND source_version IS NOT NULL
            AND source_content_hash IS NOT NULL
            AND transfer_area IS NOT NULL
            AND btrim(transfer_area) <> ''
            AND transfer_scope IS NOT NULL
            AND btrim(transfer_scope) <> '')
    )
);

SELECT public.lina_apply_agent_rls('goals.agent_skill_versions');
REVOKE ALL ON goals.agent_skill_versions FROM PUBLIC, lina_app;
GRANT SELECT ON goals.agent_skill_versions TO lina_app;

ALTER TABLE goals.agent_skills
    ADD CONSTRAINT agent_skills_active_version_fk
    FOREIGN KEY (skill_id, active_version) REFERENCES goals.agent_skill_versions (skill_id, version)
    DEFERRABLE INITIALLY DEFERRED;

CREATE FUNCTION goals.forbid_agent_skill_mutation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RAISE EXCEPTION 'agent skill history rows are immutable' USING ERRCODE = 'check_violation';
END $$;
REVOKE ALL ON FUNCTION goals.forbid_agent_skill_mutation() FROM PUBLIC;

CREATE TRIGGER agent_skill_versions_immutable
    BEFORE UPDATE OR DELETE ON goals.agent_skill_versions
    FOR EACH ROW EXECUTE FUNCTION goals.forbid_agent_skill_mutation();

-- Checked revision drafts for an agent's own skill. Promotion requires passed checks and a matching base version.
CREATE TABLE goals.agent_skill_revisions (
    revision_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    skill_id uuid NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    base_version integer NOT NULL CHECK (base_version >= 1),
    content_hash text NOT NULL CHECK (content_hash ~ '^[0-9a-f]{64}$'),
    files jsonb NOT NULL CHECK (jsonb_typeof(files) = 'array'),
    summary text NOT NULL DEFAULT '',
    diff_summary jsonb NOT NULL CHECK (jsonb_typeof(diff_summary) = 'object'),
    source_run_id uuid REFERENCES goals.runs (run_id),
    check_status text NOT NULL DEFAULT 'pending'
        CHECK (check_status IN ('pending', 'passed', 'failed')),
    check_evidence jsonb,
    checked_at timestamptz,
    status text NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'promoted', 'rejected')),
    promoted_version integer,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (skill_id, agent_id) REFERENCES goals.agent_skills (skill_id, agent_id),
    FOREIGN KEY (skill_id, base_version) REFERENCES goals.agent_skill_versions (skill_id, version),
    FOREIGN KEY (skill_id, promoted_version) REFERENCES goals.agent_skill_versions (skill_id, version),
    CHECK (
        (status = 'promoted'
            AND check_status = 'passed'
            AND promoted_version IS NOT NULL)
        OR (status <> 'promoted'
            AND promoted_version IS NULL)
    )
);
CREATE INDEX agent_skill_revisions_skill_status
    ON goals.agent_skill_revisions (skill_id, status, created_at DESC);

SELECT public.lina_apply_agent_rls('goals.agent_skill_revisions');
REVOKE ALL ON goals.agent_skill_revisions FROM PUBLIC, lina_app;
GRANT SELECT ON goals.agent_skill_revisions TO lina_app;

-- Append-only rollback records keeping why an agent reverted active_version to a prior immutable snapshot.
CREATE TABLE goals.agent_skill_rollbacks (
    rollback_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    skill_id uuid NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    from_version integer NOT NULL CHECK (from_version >= 1),
    to_version integer NOT NULL CHECK (to_version >= 1),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    rolled_back_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (skill_id, agent_id) REFERENCES goals.agent_skills (skill_id, agent_id),
    FOREIGN KEY (skill_id, from_version) REFERENCES goals.agent_skill_versions (skill_id, version),
    FOREIGN KEY (skill_id, to_version) REFERENCES goals.agent_skill_versions (skill_id, version)
);
CREATE INDEX agent_skill_rollbacks_skill_at
    ON goals.agent_skill_rollbacks (skill_id, rolled_back_at DESC);

SELECT public.lina_apply_agent_rls('goals.agent_skill_rollbacks');
REVOKE ALL ON goals.agent_skill_rollbacks FROM PUBLIC, lina_app;
GRANT SELECT ON goals.agent_skill_rollbacks TO lina_app;

CREATE TRIGGER agent_skill_rollbacks_immutable
    BEFORE UPDATE OR DELETE ON goals.agent_skill_rollbacks
    FOR EACH ROW EXECUTE FUNCTION goals.forbid_agent_skill_mutation();

-- Write-once record of the single effective skill revision chosen for each (run_id, skill_name).
-- Keeps kit selection, worker delivery, and verifier agreement auditable even under name collisions.
CREATE TABLE goals.run_skill_revisions (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    skill_name text NOT NULL CHECK (skill_name ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'),
    source text NOT NULL CHECK (source IN ('private_kit', 'official', 'user', 'agent')),
    skill_id uuid,
    skill_version integer CHECK (skill_version IS NULL OR skill_version >= 1),
    private_kit_id uuid,
    private_kit_version integer CHECK (private_kit_version IS NULL OR private_kit_version >= 1),
    content_hash text NOT NULL CHECK (content_hash ~ '^[0-9a-f]{64}$'),
    revision_key text NOT NULL CHECK (btrim(revision_key) <> ''),
    shadowed_sources text[] NOT NULL DEFAULT '{}'::text[]
        CHECK (goals.valid_skill_sources(shadowed_sources)),
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (run_id, skill_name),
    FOREIGN KEY (skill_id, skill_version, content_hash)
        REFERENCES goals.agent_skill_versions (skill_id, version, content_hash),
    FOREIGN KEY (private_kit_id, private_kit_version)
        REFERENCES goals.private_kit_versions (kit_id, version),
    CHECK (
        (source = 'agent'
            AND skill_id IS NOT NULL
            AND skill_version IS NOT NULL
            AND private_kit_id IS NULL
            AND private_kit_version IS NULL)
        OR (source = 'private_kit'
            AND private_kit_id IS NOT NULL
            AND private_kit_version IS NOT NULL
            AND skill_id IS NULL
            AND skill_version IS NULL)
        OR (source IN ('official', 'user')
            AND skill_id IS NULL
            AND skill_version IS NULL
            AND private_kit_id IS NULL
            AND private_kit_version IS NULL)
    )
);
CREATE INDEX run_skill_revisions_agent_skill
    ON goals.run_skill_revisions (skill_id, skill_version)
    WHERE skill_id IS NOT NULL;

SELECT public.lina_apply_agent_rls('goals.run_skill_revisions');
REVOKE ALL ON goals.run_skill_revisions FROM PUBLIC, lina_app;
GRANT SELECT ON goals.run_skill_revisions TO lina_app;

CREATE TRIGGER run_skill_revisions_immutable
    BEFORE UPDATE OR DELETE ON goals.run_skill_revisions
    FOR EACH ROW EXECUTE FUNCTION goals.forbid_agent_skill_mutation();

-- Create a new agent-maintained skill with immutable version 1.
CREATE FUNCTION goals.create_agent_skill(
    p_name text,
    p_content_hash text,
    p_files jsonb,
    p_source_run_id uuid DEFAULT NULL,
    p_note text DEFAULT ''
) RETURNS TABLE (skill_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_skill_id uuid;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_source_run_id IS NOT NULL AND NOT EXISTS (
        SELECT 1
        FROM goals.runs AS r
        JOIN goals.tasks AS t USING (task_id)
        JOIN goals.goals AS g USING (goal_id)
        WHERE r.run_id = p_source_run_id AND g.agent = v_agent
    ) THEN
        RAISE EXCEPTION 'source run is not accessible to the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO goals.agent_skills (agent_id, name, active_version)
    VALUES (v_agent, p_name, 1)
    RETURNING goals.agent_skills.skill_id INTO v_skill_id;

    INSERT INTO goals.agent_skill_versions (
        skill_id, version, agent_id, content_hash, files, origin, source_run_id, note
    ) VALUES (
        v_skill_id, 1, v_agent, p_content_hash, p_files, 'created', p_source_run_id,
        coalesce(p_note, '')
    );
    RETURN QUERY SELECT v_skill_id, 1;
END $$;
REVOKE ALL ON FUNCTION goals.create_agent_skill(text, text, jsonb, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.create_agent_skill(text, text, jsonb, uuid, text) TO lina_app;

-- Draft a candidate revision against the skill's base version without changing active_version.
CREATE FUNCTION goals.draft_agent_skill_revision(
    p_skill_id uuid,
    p_base_version integer,
    p_content_hash text,
    p_files jsonb,
    p_summary text,
    p_diff_summary jsonb,
    p_source_run_id uuid DEFAULT NULL
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_skill goals.agent_skills%ROWTYPE;
    v_revision_id uuid;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_skill
    FROM goals.agent_skills AS s
    WHERE s.skill_id = p_skill_id AND s.agent_id = v_agent
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF p_source_run_id IS NOT NULL AND NOT EXISTS (
        SELECT 1
        FROM goals.runs AS r
        JOIN goals.tasks AS t USING (task_id)
        JOIN goals.goals AS g USING (goal_id)
        WHERE r.run_id = p_source_run_id AND g.agent = v_agent
    ) THEN
        RAISE EXCEPTION 'source run is not accessible to the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO goals.agent_skill_revisions (
        skill_id, agent_id, base_version, content_hash, files, summary, diff_summary, source_run_id
    ) VALUES (
        p_skill_id, v_agent, p_base_version, p_content_hash, p_files,
        coalesce(p_summary, ''), p_diff_summary, p_source_run_id
    )
    RETURNING revision_id INTO v_revision_id;
    RETURN v_revision_id;
END $$;
REVOKE ALL ON FUNCTION goals.draft_agent_skill_revision(
    uuid, integer, text, jsonb, text, jsonb, uuid
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.draft_agent_skill_revision(
    uuid, integer, text, jsonb, text, jsonb, uuid
) TO lina_app;

-- Attach deterministic check evidence to a draft revision. Passing evidence must match content_hash.
CREATE FUNCTION goals.record_agent_skill_check(
    p_revision_id uuid,
    p_status text,
    p_evidence jsonb
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_updated integer;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_status NOT IN ('passed', 'failed') THEN
        RAISE EXCEPTION 'check status must be passed or failed' USING ERRCODE = 'check_violation';
    END IF;
    UPDATE goals.agent_skill_revisions
    SET check_status = p_status,
        check_evidence = p_evidence,
        checked_at = now(),
        updated_at = now()
    WHERE revision_id = p_revision_id
      AND agent_id = v_agent
      AND status = 'draft'
      AND (p_status <> 'passed' OR p_evidence->>'content_hash' = content_hash);
    GET DIAGNOSTICS v_updated = ROW_COUNT;
    RETURN v_updated = 1;
END $$;
REVOKE ALL ON FUNCTION goals.record_agent_skill_check(uuid, text, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.record_agent_skill_check(uuid, text, jsonb) TO lina_app;

-- Promote a checked draft revision into a new immutable version if its base version is still active.
CREATE FUNCTION goals.promote_agent_skill_revision(p_revision_id uuid)
RETURNS TABLE (outcome text, skill_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_rev goals.agent_skill_revisions%ROWTYPE;
    v_skill goals.agent_skills%ROWTYPE;
    v_next_version integer;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_rev
    FROM goals.agent_skill_revisions AS r
    WHERE r.revision_id = p_revision_id AND r.agent_id = v_agent
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    SELECT * INTO v_skill
    FROM goals.agent_skills AS s
    WHERE s.skill_id = v_rev.skill_id AND s.agent_id = v_agent
    FOR UPDATE;
    IF v_rev.status <> 'draft' THEN
        RETURN QUERY SELECT 'not_draft'::text, v_rev.skill_id, v_rev.promoted_version;
        RETURN;
    END IF;
    IF v_skill.active_version <> v_rev.base_version THEN
        RETURN QUERY SELECT 'stale_base'::text, v_rev.skill_id, v_skill.active_version;
        RETURN;
    END IF;
    IF v_rev.check_status <> 'passed' THEN
        RETURN QUERY SELECT 'not_checked'::text, v_rev.skill_id, NULL::integer;
        RETURN;
    END IF;

    SELECT coalesce(max(v.version), 0) + 1 INTO v_next_version
    FROM goals.agent_skill_versions AS v
    WHERE v.skill_id = v_skill.skill_id;

    INSERT INTO goals.agent_skill_versions (
        skill_id, version, agent_id, content_hash, files, origin,
        parent_version, source_revision_id, source_run_id, note
    ) VALUES (
        v_skill.skill_id, v_next_version, v_agent, v_rev.content_hash, v_rev.files,
        'revision_promoted', v_rev.base_version, v_rev.revision_id, v_rev.source_run_id, v_rev.summary
    );

    UPDATE goals.agent_skills
    SET active_version = v_next_version, updated_at = now()
    WHERE goals.agent_skills.skill_id = v_skill.skill_id;

    UPDATE goals.agent_skill_revisions
    SET status = 'promoted',
        promoted_version = v_next_version,
        updated_at = now()
    WHERE revision_id = v_rev.revision_id;

    RETURN QUERY SELECT 'promoted'::text, v_skill.skill_id, v_next_version;
END $$;
REVOKE ALL ON FUNCTION goals.promote_agent_skill_revision(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.promote_agent_skill_revision(uuid) TO lina_app;

-- Reject a draft revision without modifying active_version.
CREATE FUNCTION goals.reject_agent_skill_revision(p_revision_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_updated integer;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE goals.agent_skill_revisions
    SET status = 'rejected', updated_at = now()
    WHERE revision_id = p_revision_id
      AND agent_id = v_agent
      AND status = 'draft';
    GET DIAGNOSTICS v_updated = ROW_COUNT;
    RETURN v_updated = 1;
END $$;
REVOKE ALL ON FUNCTION goals.reject_agent_skill_revision(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.reject_agent_skill_revision(uuid) TO lina_app;

-- Roll back active_version to a prior immutable version and append an audit record.
-- In-flight or completed runs keep their recorded revision untouched.
CREATE FUNCTION goals.rollback_agent_skill(
    p_skill_id uuid,
    p_target_version integer,
    p_reason text
) RETURNS TABLE (outcome text, from_version integer, active_version integer, content_hash text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_skill goals.agent_skills%ROWTYPE;
    v_target goals.agent_skill_versions%ROWTYPE;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_reason IS NULL OR btrim(p_reason) = '' THEN
        RAISE EXCEPTION 'rollback reason is required' USING ERRCODE = 'check_violation';
    END IF;
    SELECT * INTO v_skill
    FROM goals.agent_skills AS s
    WHERE s.skill_id = p_skill_id AND s.agent_id = v_agent
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_skill'::text, NULL::integer, NULL::integer, NULL::text;
        RETURN;
    END IF;
    SELECT * INTO v_target
    FROM goals.agent_skill_versions AS v
    WHERE v.skill_id = p_skill_id AND v.version = p_target_version AND v.agent_id = v_agent;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_skill.active_version, v_skill.active_version, NULL::text;
        RETURN;
    END IF;
    UPDATE goals.agent_skills
    SET active_version = p_target_version, updated_at = now()
    WHERE skill_id = p_skill_id;
    INSERT INTO goals.agent_skill_rollbacks (
        skill_id, agent_id, from_version, to_version, reason
    ) VALUES (
        p_skill_id, v_agent, v_skill.active_version, p_target_version, btrim(p_reason)
    );
    RETURN QUERY SELECT 'rolled_back'::text, v_skill.active_version, p_target_version, v_target.content_hash;
END $$;
REVOKE ALL ON FUNCTION goals.rollback_agent_skill(uuid, integer, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.rollback_agent_skill(uuid, integer, text) TO lina_app;

-- Record the effective skill revisions once per run (idempotent on exact match, mismatch rejected).
CREATE FUNCTION goals.record_run_skill_revisions(
    p_run_id uuid,
    p_entries jsonb
) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_run goals.runs%ROWTYPE;
    v_existing jsonb;
    v_incoming jsonb;
    v_entry jsonb;
    v_source text;
    v_skill_id uuid;
    v_skill_ver integer;
    v_kit_id uuid;
    v_kit_ver integer;
    v_hash text;
    v_shadowed text[];
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF jsonb_typeof(coalesce(p_entries, '[]'::jsonb)) <> 'array' THEN
        RAISE EXCEPTION 'entries must be a JSON array' USING ERRCODE = 'check_violation';
    END IF;
    SELECT r.* INTO v_run
    FROM goals.runs AS r
    JOIN goals.tasks AS t USING (task_id)
    JOIN goals.goals AS g USING (goal_id)
    WHERE r.run_id = p_run_id AND g.agent = v_agent
    FOR UPDATE OF r;
    IF NOT FOUND THEN
        RETURN 'missing_run';
    END IF;

    SELECT coalesce(jsonb_agg(jsonb_build_object(
        'skill_name', skill_name,
        'source', source,
        'skill_id', skill_id,
        'skill_version', skill_version,
        'private_kit_id', private_kit_id,
        'private_kit_version', private_kit_version,
        'content_hash', content_hash,
        'revision_key', revision_key,
        'shadowed_sources', shadowed_sources
    ) ORDER BY skill_name), '[]'::jsonb)
    INTO v_existing
    FROM goals.run_skill_revisions
    WHERE run_id = p_run_id;

    SELECT coalesce(jsonb_agg(jsonb_build_object(
        'skill_name', e->>'skill_name',
        'source', e->>'source',
        'skill_id', nullif(e->>'skill_id', '')::uuid,
        'skill_version', nullif(e->>'skill_version', '')::integer,
        'private_kit_id', nullif(e->>'private_kit_id', '')::uuid,
        'private_kit_version', nullif(e->>'private_kit_version', '')::integer,
        'content_hash', e->>'content_hash',
        'revision_key', e->>'revision_key',
        'shadowed_sources', coalesce(
            ARRAY(SELECT jsonb_array_elements_text(coalesce(e->'shadowed_sources', '[]'::jsonb)) ORDER BY 1),
            '{}'::text[]
        )
    ) ORDER BY e->>'skill_name'), '[]'::jsonb)
    INTO v_incoming
    FROM jsonb_array_elements(p_entries) AS e;

    IF jsonb_array_length(v_existing) > 0 THEN
        IF v_existing = v_incoming THEN
            RETURN 'already_recorded';
        END IF;
        RETURN 'mismatch';
    END IF;

    FOR v_entry IN SELECT value FROM jsonb_array_elements(p_entries) LOOP
        v_source := v_entry->>'source';
        v_skill_id := nullif(v_entry->>'skill_id', '')::uuid;
        v_skill_ver := nullif(v_entry->>'skill_version', '')::integer;
        v_kit_id := nullif(v_entry->>'private_kit_id', '')::uuid;
        v_kit_ver := nullif(v_entry->>'private_kit_version', '')::integer;
        v_hash := v_entry->>'content_hash';
        v_shadowed := coalesce(
            ARRAY(SELECT jsonb_array_elements_text(coalesce(v_entry->'shadowed_sources', '[]'::jsonb)) ORDER BY 1),
            '{}'::text[]
        );

        IF v_source = 'agent' AND NOT EXISTS (
            SELECT 1
            FROM goals.agent_skill_versions AS v
            WHERE v.skill_id = v_skill_id
              AND v.version = v_skill_ver
              AND v.content_hash = v_hash
              AND v.agent_id = v_agent
        ) THEN
            RAISE EXCEPTION 'agent skill version % v% is not accessible to the caller', v_skill_id, v_skill_ver
                USING ERRCODE = 'insufficient_privilege';
        END IF;

        IF v_source = 'private_kit' AND (
            v_run.kit_origin <> 'private'
            OR v_run.private_kit_id IS DISTINCT FROM v_kit_id
            OR v_run.private_kit_version IS DISTINCT FROM v_kit_ver
        ) THEN
            RAISE EXCEPTION 'private kit skill does not match the run pin'
                USING ERRCODE = 'check_violation';
        END IF;

        INSERT INTO goals.run_skill_revisions (
            run_id, agent_id, skill_name, source, skill_id, skill_version,
            private_kit_id, private_kit_version, content_hash, revision_key, shadowed_sources
        ) VALUES (
            p_run_id, v_agent, v_entry->>'skill_name', v_source, v_skill_id, v_skill_ver,
            v_kit_id, v_kit_ver, v_hash, v_entry->>'revision_key', v_shadowed
        );
    END LOOP;
    RETURN 'recorded';
END $$;
REVOKE ALL ON FUNCTION goals.record_run_skill_revisions(uuid, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.record_run_skill_revisions(uuid, jsonb) TO lina_app;

CREATE FUNCTION world.transfer_agents_eligible(
    p_from_agent text,
    p_to_agent text,
    p_area text,
    p_scope text
) RETURNS text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN NOT EXISTS (SELECT 1 FROM world.agents WHERE agent_id = p_from_agent)
          OR NOT EXISTS (SELECT 1 FROM world.agents WHERE agent_id = p_to_agent)
            THEN 'missing_agent'
        WHEN NOT EXISTS (
            SELECT 1
            FROM world.responsibilities AS r
            WHERE r.area = p_area
              AND r.scope = p_scope
              AND r.agent_id = p_to_agent
              AND r.is_default
        ) THEN 'not_default'
        ELSE 'ok'
    END;
$$;
REVOKE ALL ON FUNCTION world.transfer_agents_eligible(text, text, text, text) FROM PUBLIC, lina_app;

-- Copy only explicitly selected skills from p_from_agent to p_to_agent with provenance on an
-- explicit area transfer. Owner-only: lina_app can never copy another agent's skills directly.
CREATE FUNCTION goals.transfer_agent_skills(
    p_from_agent text,
    p_to_agent text,
    p_area text,
    p_scope text,
    p_skill_ids uuid[]
) RETURNS TABLE (
    new_skill_id uuid,
    name text,
    source_skill_id uuid,
    source_version integer,
    source_content_hash text
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_area text := lower(btrim(coalesce(p_area, '')));
    v_scope text := lower(btrim(coalesce(nullif(p_scope, ''), 'default')));
    v_sid uuid;
    v_src goals.agent_skills%ROWTYPE;
    v_ver goals.agent_skill_versions%ROWTYPE;
    v_new_id uuid;
BEGIN
    IF btrim(coalesce(p_from_agent, '')) = '' OR btrim(coalesce(p_to_agent, '')) = '' THEN
        RAISE EXCEPTION 'source and destination agents are required' USING ERRCODE = 'check_violation';
    END IF;
    IF p_from_agent = p_to_agent THEN
        RAISE EXCEPTION 'area transfer requires two distinct agents' USING ERRCODE = 'check_violation';
    END IF;
    IF v_area = '' OR v_scope = '' THEN
        RAISE EXCEPTION 'area and scope are required' USING ERRCODE = 'check_violation';
    END IF;
    IF p_skill_ids IS NULL OR cardinality(p_skill_ids) = 0 THEN
        RAISE EXCEPTION 'at least one skill must be selected for transfer' USING ERRCODE = 'check_violation';
    END IF;
    IF cardinality(p_skill_ids) <> (SELECT count(DISTINCT id) FROM unnest(p_skill_ids) AS id WHERE id IS NOT NULL) THEN
        RAISE EXCEPTION 'selected skill ids must be non-null and unique' USING ERRCODE = 'check_violation';
    END IF;
    CASE world.transfer_agents_eligible(p_from_agent, p_to_agent, v_area, v_scope)
        WHEN 'ok' THEN NULL;
        WHEN 'missing_agent' THEN
            RAISE EXCEPTION 'source and destination agents must exist' USING ERRCODE = 'foreign_key_violation';
        ELSE
            RAISE EXCEPTION 'destination agent % is not the explicit default for %/%', p_to_agent, v_area, v_scope
                USING ERRCODE = 'insufficient_privilege';
    END CASE;

    FOREACH v_sid IN ARRAY p_skill_ids LOOP
        SELECT * INTO v_src
        FROM goals.agent_skills AS s
        WHERE s.skill_id = v_sid AND s.agent_id = p_from_agent
        FOR SHARE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'selected skill % is not owned by %', v_sid, p_from_agent
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        IF EXISTS (
            SELECT 1 FROM goals.agent_skills AS d
            WHERE d.agent_id = p_to_agent AND d.name = v_src.name
        ) THEN
            RAISE EXCEPTION 'destination agent % already has a skill named %', p_to_agent, v_src.name
                USING ERRCODE = 'unique_violation';
        END IF;
        SELECT * INTO v_ver
        FROM goals.agent_skill_versions AS v
        WHERE v.skill_id = v_src.skill_id AND v.version = v_src.active_version AND v.agent_id = p_from_agent;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'active version % missing for skill %', v_src.active_version, v_src.skill_id
                USING ERRCODE = 'data_exception';
        END IF;

        INSERT INTO goals.agent_skills (agent_id, name, active_version)
        VALUES (p_to_agent, v_src.name, 1)
        RETURNING skill_id INTO v_new_id;

        INSERT INTO goals.agent_skill_versions (
            skill_id, version, agent_id, content_hash, files, origin,
            source_run_id, source_agent_id, source_skill_id, source_version,
            source_content_hash, transfer_area, transfer_scope, note
        ) VALUES (
            v_new_id, 1, p_to_agent, v_ver.content_hash, v_ver.files, 'transferred_copy',
            NULL, p_from_agent, v_src.skill_id, v_ver.version,
            v_ver.content_hash, v_area, v_scope, 'explicit area transfer copy'
        );

        RETURN QUERY SELECT v_new_id, v_src.name, v_src.skill_id, v_ver.version, v_ver.content_hash;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION goals.transfer_agent_skills(text, text, text, text, uuid[]) FROM PUBLIC, lina_app;
