-- Normalized per-user private work kits with immutable version snapshots,
-- verification- and approval-gated candidate revisions, and per-run version pinning (lina#1183).
-- PG 15 compatible; zero existing rows removed or rewritten.
-- Rollback: DROP TRIGGER guard_run_kit_pin ON goals.runs;
--   DROP FUNCTION goals.guard_run_kit_pin(), goals.pin_run_private_kit(uuid, uuid, integer),
--   goals.rollback_private_kit(uuid, integer), goals.reject_private_kit_candidate(uuid),
--   goals.approve_private_kit_candidate(uuid, boolean, boolean),
--   goals.record_private_kit_verification(uuid, text, jsonb),
--   goals.draft_private_kit_candidate(uuid, integer, text, text, jsonb, text[], uuid, uuid, text, jsonb, jsonb),
--   goals.create_private_kit(text, text, text, jsonb, text[]),
--   goals.forbid_private_kit_version_mutation(), goals.valid_secret_names(text[]);
--   ALTER TABLE goals.runs DROP CONSTRAINT runs_private_kit_fk, DROP CONSTRAINT runs_private_kit_shape,
--   DROP COLUMN private_kit_hash, DROP COLUMN private_kit_version, DROP COLUMN private_kit_id,
--   DROP COLUMN kit_origin;
--   ALTER TABLE goals.private_kits DROP CONSTRAINT private_kits_active_version_fk;
--   DROP TABLE goals.private_kit_candidates, goals.private_kit_versions, goals.private_kits;

CREATE FUNCTION goals.valid_secret_names(p_names text[]) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT NOT EXISTS (
        SELECT 1
        FROM unnest(coalesce(p_names, '{}'::text[])) AS n
        WHERE n IS NULL OR n !~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
    );
$$;
REVOKE ALL ON FUNCTION goals.valid_secret_names(text[]) FROM PUBLIC;

-- User-scoped private work kit identity and active version pointer.
-- Only personal holders ('owner' or 'roster:<id>') may own a private kit; groups are refused.
CREATE TABLE goals.private_kits (
    kit_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (holder = 'owner' OR holder ~ '^roster:[1-9][0-9]{0,17}$'),
    kind text NOT NULL CHECK (
        kind ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
        AND lower(kind) NOT IN ('code', 'image', 'operations', 'research', 'transcribe', 'other')
    ),
    active_version integer NOT NULL DEFAULT 1 CHECK (active_version >= 1),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, holder, kind),
    UNIQUE (kit_id, agent_id, holder)
);

SELECT public.lina_apply_agent_rls('goals.private_kits');
SELECT public.lina_apply_holder_rls('goals.private_kits'::regclass);
REVOKE ALL ON goals.private_kits FROM lina_app;
GRANT SELECT ON goals.private_kits TO lina_app;

-- Strictly immutable version snapshots (content hash + version number).
-- Secret values are never stored here; secret_names lists declared environment variable names only.
CREATE TABLE goals.private_kit_versions (
    kit_id uuid NOT NULL,
    version integer NOT NULL CHECK (version >= 1),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (holder = 'owner' OR holder ~ '^roster:[1-9][0-9]{0,17}$'),
    content_hash text NOT NULL CHECK (content_hash ~ '^[0-9a-f]{64}$'),
    manifest_yaml text NOT NULL CHECK (btrim(manifest_yaml) <> ''),
    skills jsonb NOT NULL CHECK (jsonb_typeof(skills) = 'array'),
    secret_names text[] NOT NULL DEFAULT '{}' CHECK (goals.valid_secret_names(secret_names)),
    created_by text NOT NULL CHECK (created_by IN ('user', 'candidate_approved')),
    source_candidate_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kit_id, version),
    UNIQUE (kit_id, version, content_hash),
    FOREIGN KEY (kit_id, agent_id, holder) REFERENCES goals.private_kits (kit_id, agent_id, holder)
);

SELECT public.lina_apply_agent_rls('goals.private_kit_versions');
SELECT public.lina_apply_holder_rls('goals.private_kit_versions'::regclass);
REVOKE ALL ON goals.private_kit_versions FROM lina_app;
GRANT SELECT ON goals.private_kit_versions TO lina_app;

ALTER TABLE goals.private_kits
    ADD CONSTRAINT private_kits_active_version_fk
    FOREIGN KEY (kit_id, active_version) REFERENCES goals.private_kit_versions (kit_id, version)
    DEFERRABLE INITIALLY DEFERRED;

CREATE FUNCTION goals.forbid_private_kit_version_mutation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RAISE EXCEPTION 'private kit versions are immutable' USING ERRCODE = 'check_violation';
END $$;
REVOKE ALL ON FUNCTION goals.forbid_private_kit_version_mutation() FROM PUBLIC;

CREATE TRIGGER private_kit_versions_immutable
    BEFORE UPDATE OR DELETE ON goals.private_kit_versions
    FOR EACH ROW EXECUTE FUNCTION goals.forbid_private_kit_version_mutation();

-- Candidate revisions drafted from the completion/learning loop (#1145).
-- Candidates cannot become active without passed verification, explicit user approval,
-- and explicit escalation confirmation whenever permissions/spend expand.
CREATE TABLE goals.private_kit_candidates (
    candidate_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kit_id uuid NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (holder = 'owner' OR holder ~ '^roster:[1-9][0-9]{0,17}$'),
    base_version integer NOT NULL CHECK (base_version >= 1),
    content_hash text NOT NULL CHECK (content_hash ~ '^[0-9a-f]{64}$'),
    manifest_yaml text NOT NULL CHECK (btrim(manifest_yaml) <> ''),
    skills jsonb NOT NULL CHECK (jsonb_typeof(skills) = 'array'),
    secret_names text[] NOT NULL DEFAULT '{}' CHECK (goals.valid_secret_names(secret_names)),
    source_run_id uuid REFERENCES goals.runs (run_id),
    source_finding_id uuid,
    learning_summary text NOT NULL DEFAULT '',
    diff_summary jsonb NOT NULL CHECK (jsonb_typeof(diff_summary) = 'object'),
    escalations jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(escalations) = 'array'),
    requires_escalation_confirm boolean NOT NULL DEFAULT false,
    verification_status text NOT NULL DEFAULT 'pending'
        CHECK (verification_status IN ('pending', 'passed', 'failed')),
    verification_evidence jsonb,
    verified_at timestamptz,
    status text NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'approved', 'rejected')),
    approved_version integer,
    escalation_confirmed boolean NOT NULL DEFAULT false,
    approved_by text CHECK (approved_by IS NULL OR approved_by = holder),
    approved_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (kit_id, agent_id, holder) REFERENCES goals.private_kits (kit_id, agent_id, holder),
    FOREIGN KEY (kit_id, base_version) REFERENCES goals.private_kit_versions (kit_id, version),
    FOREIGN KEY (kit_id, approved_version) REFERENCES goals.private_kit_versions (kit_id, version),
    CHECK (requires_escalation_confirm = (jsonb_array_length(escalations) > 0)),
    CHECK (
        (status = 'approved'
            AND verification_status = 'passed'
            AND approved_version IS NOT NULL
            AND approved_by = holder
            AND approved_at IS NOT NULL
            AND (NOT requires_escalation_confirm OR escalation_confirmed))
        OR (status <> 'approved'
            AND approved_version IS NULL
            AND approved_by IS NULL
            AND approved_at IS NULL)
    )
);
CREATE INDEX private_kit_candidates_kit_status
    ON goals.private_kit_candidates (kit_id, status, created_at DESC);

SELECT public.lina_apply_agent_rls('goals.private_kit_candidates');
SELECT public.lina_apply_holder_rls('goals.private_kit_candidates'::regclass);
REVOKE ALL ON goals.private_kit_candidates FROM lina_app;
GRANT SELECT ON goals.private_kit_candidates TO lina_app;

-- Per-run kit origin and exact immutable private kit pin (write-once before run starts).
ALTER TABLE goals.runs
    ADD COLUMN kit_origin text NOT NULL DEFAULT 'bundled'
        CHECK (kit_origin IN ('bundled', 'plugin', 'private')),
    ADD COLUMN private_kit_id uuid,
    ADD COLUMN private_kit_version integer,
    ADD COLUMN private_kit_hash text,
    ADD CONSTRAINT runs_private_kit_shape CHECK (
        (kit_origin = 'private'
            AND private_kit_id IS NOT NULL
            AND private_kit_version IS NOT NULL
            AND private_kit_hash IS NOT NULL)
        OR (kit_origin <> 'private'
            AND private_kit_id IS NULL
            AND private_kit_version IS NULL
            AND private_kit_hash IS NULL)
    ),
    ADD CONSTRAINT runs_private_kit_fk
        FOREIGN KEY (private_kit_id, private_kit_version, private_kit_hash)
        REFERENCES goals.private_kit_versions (kit_id, version, content_hash);

CREATE FUNCTION goals.guard_run_kit_pin() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF (OLD.private_kit_id IS NOT NULL OR OLD.started_runtime IS NOT NULL OR OLD.state <> 'queued')
       AND (NEW.kit_origin IS DISTINCT FROM OLD.kit_origin
            OR NEW.private_kit_id IS DISTINCT FROM OLD.private_kit_id
            OR NEW.private_kit_version IS DISTINCT FROM OLD.private_kit_version
            OR NEW.private_kit_hash IS DISTINCT FROM OLD.private_kit_hash)
    THEN
        RAISE EXCEPTION 'pinned kit version on run % cannot change', OLD.run_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION goals.guard_run_kit_pin() FROM PUBLIC;

CREATE TRIGGER guard_run_kit_pin
    BEFORE UPDATE ON goals.runs
    FOR EACH ROW EXECUTE FUNCTION goals.guard_run_kit_pin();

-- Create a new user-private work kit with immutable version 1.
CREATE FUNCTION goals.create_private_kit(
    p_kind text,
    p_content_hash text,
    p_manifest_yaml text,
    p_skills jsonb,
    p_secret_names text[]
) RETURNS TABLE (kit_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_kit_id uuid;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder <> 'owner' AND v_holder !~ '^roster:[1-9][0-9]{0,17}$' THEN
        RAISE EXCEPTION 'private kits require a personal holder' USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO goals.private_kits (agent_id, holder, kind, active_version)
    VALUES (v_agent, v_holder, p_kind, 1)
    RETURNING goals.private_kits.kit_id INTO v_kit_id;

    INSERT INTO goals.private_kit_versions (
        kit_id, version, agent_id, holder, content_hash, manifest_yaml, skills, secret_names, created_by
    ) VALUES (
        v_kit_id, 1, v_agent, v_holder, p_content_hash, p_manifest_yaml, p_skills,
        coalesce(p_secret_names, '{}'::text[]), 'user'
    );
    RETURN QUERY SELECT v_kit_id, 1;
END $$;
REVOKE ALL ON FUNCTION goals.create_private_kit(text, text, text, jsonb, text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.create_private_kit(text, text, text, jsonb, text[]) TO lina_app;

-- Draft an unapproved candidate revision against the kit's base version.
CREATE FUNCTION goals.draft_private_kit_candidate(
    p_kit_id uuid,
    p_base_version integer,
    p_content_hash text,
    p_manifest_yaml text,
    p_skills jsonb,
    p_secret_names text[],
    p_source_run_id uuid,
    p_source_finding_id uuid,
    p_learning_summary text,
    p_diff_summary jsonb,
    p_escalations jsonb
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_kit goals.private_kits%ROWTYPE;
    v_escalations jsonb := coalesce(p_escalations, '[]'::jsonb);
    v_candidate_id uuid;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_kit
    FROM goals.private_kits AS k
    WHERE k.kit_id = p_kit_id AND k.agent_id = v_agent AND k.holder = v_holder
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF p_source_run_id IS NOT NULL THEN
        IF v_holder <> 'owner' OR NOT EXISTS (
            SELECT 1
            FROM goals.runs AS r
            JOIN goals.tasks AS t USING (task_id)
            JOIN goals.goals AS g USING (goal_id)
            WHERE r.run_id = p_source_run_id AND g.agent = v_agent
        ) THEN
            RAISE EXCEPTION 'source run is not accessible to the caller'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    INSERT INTO goals.private_kit_candidates (
        kit_id, agent_id, holder, base_version, content_hash, manifest_yaml, skills, secret_names,
        source_run_id, source_finding_id, learning_summary, diff_summary, escalations,
        requires_escalation_confirm
    ) VALUES (
        p_kit_id, v_agent, v_holder, p_base_version, p_content_hash, p_manifest_yaml, p_skills,
        coalesce(p_secret_names, '{}'::text[]), p_source_run_id, p_source_finding_id,
        coalesce(p_learning_summary, ''), p_diff_summary, v_escalations,
        (jsonb_array_length(v_escalations) > 0)
    )
    RETURNING candidate_id INTO v_candidate_id;
    RETURN v_candidate_id;
END $$;
REVOKE ALL ON FUNCTION goals.draft_private_kit_candidate(
    uuid, integer, text, text, jsonb, text[], uuid, uuid, text, jsonb, jsonb
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.draft_private_kit_candidate(
    uuid, integer, text, text, jsonb, text[], uuid, uuid, text, jsonb, jsonb
) TO lina_app;

-- Attach deterministic verification results to a draft candidate.
CREATE FUNCTION goals.record_private_kit_verification(
    p_candidate_id uuid,
    p_status text,
    p_evidence jsonb
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_updated integer;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_status NOT IN ('passed', 'failed') THEN
        RAISE EXCEPTION 'verification status must be passed or failed' USING ERRCODE = 'check_violation';
    END IF;
    UPDATE goals.private_kit_candidates
    SET verification_status = p_status,
        verification_evidence = p_evidence,
        verified_at = now(),
        updated_at = now()
    WHERE candidate_id = p_candidate_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND status = 'draft'
      AND (p_status <> 'passed' OR p_evidence->>'content_hash' = content_hash);
    GET DIAGNOSTICS v_updated = ROW_COUNT;
    RETURN v_updated = 1;
END $$;
REVOKE ALL ON FUNCTION goals.record_private_kit_verification(uuid, text, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.record_private_kit_verification(uuid, text, jsonb) TO lina_app;

-- Promote a verified draft candidate to a new immutable version only with explicit user approval
-- and, when permissions or spend expand, explicit escalation confirmation.
CREATE FUNCTION goals.approve_private_kit_candidate(
    p_candidate_id uuid,
    p_explicit_user_approval boolean,
    p_confirm_escalations boolean
) RETURNS TABLE (outcome text, kit_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_cand goals.private_kit_candidates%ROWTYPE;
    v_kit goals.private_kits%ROWTYPE;
    v_next_version integer;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_cand
    FROM goals.private_kit_candidates AS c
    WHERE c.candidate_id = p_candidate_id AND c.agent_id = v_agent AND c.holder = v_holder
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    SELECT * INTO v_kit
    FROM goals.private_kits AS k
    WHERE k.kit_id = v_cand.kit_id AND k.agent_id = v_agent AND k.holder = v_holder
    FOR UPDATE;
    IF v_cand.status <> 'draft' THEN
        RETURN QUERY SELECT 'not_draft'::text, v_cand.kit_id, v_cand.approved_version;
        RETURN;
    END IF;
    IF v_kit.active_version <> v_cand.base_version THEN
        RETURN QUERY SELECT 'stale_base'::text, v_cand.kit_id, v_kit.active_version;
        RETURN;
    END IF;
    IF p_explicit_user_approval IS DISTINCT FROM true THEN
        RETURN QUERY SELECT 'approval_required'::text, v_cand.kit_id, NULL::integer;
        RETURN;
    END IF;
    IF v_cand.verification_status <> 'passed' THEN
        RETURN QUERY SELECT 'not_verified'::text, v_cand.kit_id, NULL::integer;
        RETURN;
    END IF;
    IF v_cand.requires_escalation_confirm AND p_confirm_escalations IS DISTINCT FROM true THEN
        RETURN QUERY SELECT 'escalation_confirmation_required'::text, v_cand.kit_id, NULL::integer;
        RETURN;
    END IF;

    SELECT coalesce(max(v.version), 0) + 1 INTO v_next_version
    FROM goals.private_kit_versions AS v
    WHERE v.kit_id = v_kit.kit_id;

    INSERT INTO goals.private_kit_versions (
        kit_id, version, agent_id, holder, content_hash, manifest_yaml, skills, secret_names,
        created_by, source_candidate_id
    ) VALUES (
        v_kit.kit_id, v_next_version, v_agent, v_holder, v_cand.content_hash, v_cand.manifest_yaml,
        v_cand.skills, v_cand.secret_names, 'candidate_approved', v_cand.candidate_id
    );

    UPDATE goals.private_kits
    SET active_version = v_next_version, updated_at = now()
    WHERE goals.private_kits.kit_id = v_kit.kit_id;

    UPDATE goals.private_kit_candidates
    SET status = 'approved',
        approved_version = v_next_version,
        escalation_confirmed = (p_confirm_escalations IS TRUE),
        approved_by = v_holder,
        approved_at = now(),
        updated_at = now()
    WHERE candidate_id = v_cand.candidate_id;

    RETURN QUERY SELECT 'approved'::text, v_kit.kit_id, v_next_version;
END $$;
REVOKE ALL ON FUNCTION goals.approve_private_kit_candidate(uuid, boolean, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.approve_private_kit_candidate(uuid, boolean, boolean) TO lina_app;

-- Reject a draft candidate without altering the kit's active version.
CREATE FUNCTION goals.reject_private_kit_candidate(p_candidate_id uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_updated integer;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE goals.private_kit_candidates
    SET status = 'rejected', updated_at = now()
    WHERE candidate_id = p_candidate_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND status = 'draft';
    GET DIAGNOSTICS v_updated = ROW_COUNT;
    RETURN v_updated = 1;
END $$;
REVOKE ALL ON FUNCTION goals.reject_private_kit_candidate(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.reject_private_kit_candidate(uuid) TO lina_app;

-- Roll back the active version pointer to any prior immutable version.
-- Runs that already pinned another version keep their pinned version untouched.
CREATE FUNCTION goals.rollback_private_kit(
    p_kit_id uuid,
    p_target_version integer
) RETURNS TABLE (outcome text, previous_version integer, active_version integer, content_hash text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_kit goals.private_kits%ROWTYPE;
    v_target goals.private_kit_versions%ROWTYPE;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_kit
    FROM goals.private_kits AS k
    WHERE k.kit_id = p_kit_id AND k.agent_id = v_agent AND k.holder = v_holder
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_kit'::text, NULL::integer, NULL::integer, NULL::text;
        RETURN;
    END IF;
    SELECT * INTO v_target
    FROM goals.private_kit_versions AS v
    WHERE v.kit_id = p_kit_id AND v.version = p_target_version AND v.agent_id = v_agent AND v.holder = v_holder;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_kit.active_version, v_kit.active_version, NULL::text;
        RETURN;
    END IF;
    UPDATE goals.private_kits
    SET active_version = p_target_version, updated_at = now()
    WHERE kit_id = p_kit_id;
    RETURN QUERY SELECT 'rolled_back'::text, v_kit.active_version, p_target_version, v_target.content_hash;
END $$;
REVOKE ALL ON FUNCTION goals.rollback_private_kit(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.rollback_private_kit(uuid, integer) TO lina_app;

-- Pin an exact immutable version of the caller's private kit onto a queued run (owner-only, since goals.runs is owner-only).
CREATE FUNCTION goals.pin_run_private_kit(
    p_run_id uuid,
    p_kit_id uuid,
    p_version integer DEFAULT NULL
) RETURNS TABLE (outcome text, kit_id uuid, version integer, content_hash text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_kit goals.private_kits%ROWTYPE;
    v_ver goals.private_kit_versions%ROWTYPE;
    v_run goals.runs%ROWTYPE;
    v_target_version integer;
BEGIN
    IF v_agent IS NULL OR v_holder IS NULL THEN
        RAISE EXCEPTION 'agent and holder are required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder <> 'owner' THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::uuid, NULL::integer, NULL::text;
        RETURN;
    END IF;
    SELECT * INTO v_kit
    FROM goals.private_kits AS k
    WHERE k.kit_id = p_kit_id AND k.agent_id = v_agent AND k.holder = v_holder
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_kit'::text, NULL::uuid, NULL::integer, NULL::text;
        RETURN;
    END IF;
    v_target_version := coalesce(p_version, v_kit.active_version);
    SELECT * INTO v_ver
    FROM goals.private_kit_versions AS v
    WHERE v.kit_id = p_kit_id AND v.version = v_target_version AND v.agent_id = v_agent AND v.holder = v_holder;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, p_kit_id, NULL::integer, NULL::text;
        RETURN;
    END IF;
    SELECT r.* INTO v_run
    FROM goals.runs AS r
    JOIN goals.tasks AS t USING (task_id)
    JOIN goals.goals AS g USING (goal_id)
    WHERE r.run_id = p_run_id AND g.agent = v_agent
    FOR UPDATE OF r;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_run'::text, p_kit_id, NULL::integer, NULL::text;
        RETURN;
    END IF;
    IF v_run.private_kit_id IS NOT NULL OR v_run.started_runtime IS NOT NULL OR v_run.state <> 'queued' THEN
        RETURN QUERY SELECT 'already_pinned_or_started'::text, v_run.private_kit_id, v_run.private_kit_version, v_run.private_kit_hash;
        RETURN;
    END IF;
    UPDATE goals.runs
    SET kit_origin = 'private',
        private_kit_id = v_kit.kit_id,
        private_kit_version = v_ver.version,
        private_kit_hash = v_ver.content_hash
    WHERE run_id = p_run_id;
    RETURN QUERY SELECT 'pinned'::text, v_kit.kit_id, v_ver.version, v_ver.content_hash;
END $$;
REVOKE ALL ON FUNCTION goals.pin_run_private_kit(uuid, uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.pin_run_private_kit(uuid, uuid, integer) TO lina_app;
