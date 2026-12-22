-- Private per-agent inner layer notes under the memory domain (lina#567).
-- Stores what an agent felt, what it would have said plainly, what it still holds, and whether that
-- has been let go, apart from surface memory and apart from world.bonds (no numeric score or
-- strength column). Writes go solely through SECURITY DEFINER routines in schema memory; direct
-- lina_app DML is revoked. Forgetting or deleting a cited message removes dependent notes;
-- correcting a cited message withdraws dependent notes without touching the message or person page.
-- Rollback: DROP TRIGGER inner_notes_withdraw_on_message_correction ON talk.messages;
--     DROP TRIGGER inner_notes_remove_on_message_delete ON talk.messages;
--     DROP TRIGGER inner_notes_remove_on_message_forget ON talk.messages;
--     DROP FUNCTION talk.inner_notes_on_message_correction(),
--         talk.inner_notes_on_message_delete(),
--         talk.inner_notes_on_message_forget(),
--         talk.lock_inner_message_source(text, text, bigint, text),
--         memory.withdraw_inner_notes_for_message(bigint, timestamptz),
--         memory.remove_inner_notes_for_message(bigint),
--         memory.release_inner_note_admission(uuid, uuid),
--         memory.confirm_inner_note_admission(uuid, uuid, timestamptz),
--         memory.claim_inner_note_admission(uuid, uuid, timestamptz),
--         memory.let_go_inner_note(uuid, timestamptz),
--         memory.record_inner_note(text, text, bigint, text, uuid, text, text, text, text, timestamptz),
--         memory.inner_valid_text(text, boolean, integer);
--     DROP TABLE memory.inner_notes;

CREATE FUNCTION memory.inner_valid_text(
    p_text text,
    p_allow_empty boolean,
    p_max_chars integer
) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_text IS NOT NULL
       AND char_length(p_text) <= p_max_chars
       AND p_text !~ '[[:cntrl:]]'
       AND (p_allow_empty OR btrim(p_text) <> '');
$$;
REVOKE ALL ON FUNCTION memory.inner_valid_text(text, boolean, integer) FROM PUBLIC, lina_app;

-- Created in schema memory so the DDL event trigger (0206) enables and forces agent RLS.
-- No numeric score or strength column exists here; bond strength lives only on world.bonds (#179).
CREATE TABLE memory.inner_notes (
    note_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (public.lina_valid_holder(holder)),
    written_at timestamptz NOT NULL DEFAULT now(),
    source_kind text NOT NULL CHECK (source_kind IN ('message', 'goal', 'timer')),
    source_message_id bigint,
    source_revision text,
    source_goal_id uuid,
    source_timer_key text,
    felt text NOT NULL CHECK (memory.inner_valid_text(felt, true, 240)),
    plain_unsaid text NOT NULL CHECK (memory.inner_valid_text(plain_unsaid, true, 240)),
    held text NOT NULL DEFAULT '' CHECK (memory.inner_valid_text(held, true, 240)),
    let_go boolean NOT NULL DEFAULT false,
    -- 'forgotten' is enacted by deleting the row when its cited message is forgotten or deleted.
    state text NOT NULL DEFAULT 'held'
        CHECK (state IN ('held', 'released', 'admitted', 'withdrawn')),
    released_at timestamptz,
    admission_claim_token uuid,
    admission_claim_turn_id uuid,
    admission_claimed_at timestamptz,
    admitted_at timestamptz,
    admitted_turn_id uuid,
    withdrawn_at timestamptz,
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    CHECK (
        (
            source_kind = 'message'
            AND source_message_id IS NOT NULL
            AND btrim(coalesce(source_revision, '')) <> ''
            AND source_goal_id IS NULL
            AND source_timer_key IS NULL
        )
        OR (
            source_kind = 'goal'
            AND source_goal_id IS NOT NULL
            AND source_message_id IS NULL
            AND source_revision IS NULL
            AND source_timer_key IS NULL
        )
        OR (
            source_kind = 'timer'
            AND memory.inner_valid_text(source_timer_key, false, 160)
            AND source_message_id IS NULL
            AND source_revision IS NULL
            AND source_goal_id IS NULL
        )
    ),
    CHECK (num_nonnulls(admission_claim_token, admission_claim_turn_id, admission_claimed_at) IN (0, 3)),
    CHECK (admission_claim_token IS NULL OR state IN ('held', 'released')),
    CHECK (
        (
            state = 'held'
            AND btrim(felt) <> ''
            AND btrim(plain_unsaid) <> ''
            AND NOT let_go
            AND released_at IS NULL
            AND admitted_at IS NULL
            AND admitted_turn_id IS NULL
            AND withdrawn_at IS NULL
        )
        OR (
            state = 'released'
            AND btrim(felt) <> ''
            AND btrim(plain_unsaid) <> ''
            AND let_go
            AND released_at IS NOT NULL
            AND admitted_at IS NULL
            AND admitted_turn_id IS NULL
            AND withdrawn_at IS NULL
        )
        OR (
            state = 'admitted'
            AND btrim(felt) <> ''
            AND btrim(plain_unsaid) <> ''
            AND admitted_at IS NOT NULL
            AND admitted_turn_id IS NOT NULL
            AND admission_claim_token IS NULL
            AND withdrawn_at IS NULL
        )
        OR (
            state = 'withdrawn'
            AND felt = ''
            AND plain_unsaid = ''
            AND held = ''
            AND admission_claim_token IS NULL
            AND withdrawn_at IS NOT NULL
        )
    )
);

CREATE INDEX inner_notes_agent_person_written
    ON memory.inner_notes (agent_id, person_id, written_at DESC, note_id DESC);
CREATE INDEX inner_notes_message_source
    ON memory.inner_notes (source_message_id)
    WHERE source_message_id IS NOT NULL;

REVOKE ALL ON memory.inner_notes FROM PUBLIC, lina_app;
GRANT SELECT ON memory.inner_notes TO lina_app;
ALTER POLICY lina_agent_rows ON memory.inner_notes TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());
SELECT public.lina_apply_holder_rls('memory.inner_notes'::regclass);

-- Locks and verifies a cited talk.messages row matches the calling agent and holder, is live
-- (not forgotten), and still carries the expected message_id:xmin revision.
-- Same cross-domain lock pattern as talk.lock_bond_message_source (0358_world_bonds.sql).
CREATE FUNCTION talk.lock_inner_message_source(
    p_agent_id text,
    p_holder text,
    p_message_id bigint,
    p_expected_revision text
) RETURNS boolean
    LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ok boolean := false;
BEGIN
    IF p_message_id IS NULL THEN
        RETURN false;
    END IF;
    PERFORM 1
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id
      AND m.holder = p_holder
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    SELECT m.forgotten_at IS NULL
           AND (m.message_id::text || ':' || m.xmin::text) = btrim(coalesce(p_expected_revision, ''))
      INTO v_ok
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id
      AND m.holder = p_holder;
    RETURN coalesce(v_ok, false);
END $$;
REVOKE ALL ON FUNCTION talk.lock_inner_message_source(text, text, bigint, text) FROM PUBLIC, lina_app;

-- Sole write entry point for inserting a validated cognition inner note under the calling agent.
CREATE FUNCTION memory.record_inner_note(
    p_person_id text,
    p_source_kind text,
    p_source_message_id bigint,
    p_source_revision text,
    p_source_goal_id uuid,
    p_source_timer_key text,
    p_felt text,
    p_plain_unsaid text,
    p_held text,
    p_written_at timestamptz
) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_at timestamptz := coalesce(p_written_at, now());
    v_held text := coalesce(p_held, '');
    v_rev text;
    v_timer text;
    v_note_id uuid;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to record inner note'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to record inner note'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT memory.inner_valid_text(p_felt, false, 240) THEN
        RAISE EXCEPTION 'felt must be plain single-line text of 1..240 chars'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT memory.inner_valid_text(p_plain_unsaid, false, 240) THEN
        RAISE EXCEPTION 'plain_unsaid must be plain single-line text of 1..240 chars'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT memory.inner_valid_text(v_held, true, 240) THEN
        RAISE EXCEPTION 'held must be plain single-line text of at most 240 chars'
            USING ERRCODE = 'check_violation';
    END IF;

    IF p_source_kind = 'message' THEN
        v_rev := NULLIF(btrim(p_source_revision), '');
        IF p_source_message_id IS NULL OR v_rev IS NULL
           OR p_source_goal_id IS NOT NULL OR p_source_timer_key IS NOT NULL
        THEN
            RAISE EXCEPTION 'message inner note requires message_id and source_revision only'
                USING ERRCODE = 'check_violation';
        END IF;
        -- Lock talk.messages before inserting into memory.inner_notes to match trigger lock order.
        IF NOT talk.lock_inner_message_source(v_agent, v_holder, p_source_message_id, v_rev) THEN
            RAISE EXCEPTION 'stale, forgotten, or unauthorized source message %', p_source_message_id
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF p_source_kind = 'goal' THEN
        IF p_source_goal_id IS NULL
           OR p_source_message_id IS NOT NULL OR p_source_revision IS NOT NULL
           OR p_source_timer_key IS NOT NULL
        THEN
            RAISE EXCEPTION 'goal inner note requires goal_id only'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF p_source_kind = 'timer' THEN
        IF NOT memory.inner_valid_text(p_source_timer_key, false, 160)
           OR p_source_message_id IS NOT NULL OR p_source_revision IS NOT NULL
           OR p_source_goal_id IS NOT NULL
        THEN
            RAISE EXCEPTION 'timer inner note requires a plain timer key of 1..160 chars only'
                USING ERRCODE = 'check_violation';
        END IF;
        v_timer := btrim(p_source_timer_key);
    ELSE
        RAISE EXCEPTION 'invalid inner note source_kind %', p_source_kind
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO memory.inner_notes (
        agent_id, person_id, holder, written_at,
        source_kind, source_message_id, source_revision, source_goal_id, source_timer_key,
        felt, plain_unsaid, held, let_go, state
    ) VALUES (
        v_agent, v_person, v_holder, v_at,
        p_source_kind, p_source_message_id, v_rev, p_source_goal_id, v_timer,
        btrim(p_felt), btrim(p_plain_unsaid), btrim(v_held), false, 'held'
    )
    RETURNING note_id INTO v_note_id;

    RETURN v_note_id;
END $$;
REVOKE ALL ON FUNCTION memory.record_inner_note(text, text, bigint, text, uuid, text, text, text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.record_inner_note(text, text, bigint, text, uuid, text, text, text, text, timestamptz) TO lina_app;

-- Marks a held note as let go while keeping it available for at-most-once later admission.
CREATE FUNCTION memory.let_go_inner_note(
    p_note_id uuid,
    p_at timestamptz
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_at timestamptz := coalesce(p_at, now());
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to update inner note'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to update inner note'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.inner_notes
    SET state = 'released',
        let_go = true,
        released_at = v_at,
        revision = revision + 1
    WHERE note_id = p_note_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND state = 'held';
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.let_go_inner_note(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.let_go_inner_note(uuid, timestamptz) TO lina_app;

-- Atomically claims a held or released note with non-empty held text for one reply/chance.
CREATE FUNCTION memory.claim_inner_note_admission(
    p_note_id uuid,
    p_turn_id uuid,
    p_at timestamptz
) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_at timestamptz := coalesce(p_at, now());
    v_token uuid;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to claim inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to claim inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_turn_id IS NULL THEN
        RAISE EXCEPTION 'turn_id required to claim inner note admission'
            USING ERRCODE = 'check_violation';
    END IF;
    v_token := gen_random_uuid();
    UPDATE memory.inner_notes
    SET admission_claim_token = v_token,
        admission_claim_turn_id = p_turn_id,
        admission_claimed_at = v_at,
        revision = revision + 1
    WHERE note_id = p_note_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND state IN ('held', 'released')
      AND btrim(held) <> ''
      AND admitted_at IS NULL
      AND admission_claim_token IS NULL;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    RETURN v_token;
END $$;
REVOKE ALL ON FUNCTION memory.claim_inner_note_admission(uuid, uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.claim_inner_note_admission(uuid, uuid, timestamptz) TO lina_app;

-- Consumes a matching claim once the reply has actually been sent.
CREATE FUNCTION memory.confirm_inner_note_admission(
    p_note_id uuid,
    p_claim_token uuid,
    p_at timestamptz
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_at timestamptz := coalesce(p_at, now());
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to confirm inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to confirm inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_claim_token IS NULL THEN
        RETURN false;
    END IF;
    UPDATE memory.inner_notes
    SET state = 'admitted',
        admitted_at = v_at,
        admitted_turn_id = admission_claim_turn_id,
        admission_claim_token = NULL,
        admission_claim_turn_id = NULL,
        admission_claimed_at = NULL,
        revision = revision + 1
    WHERE note_id = p_note_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND state IN ('held', 'released')
      AND admission_claim_token = p_claim_token;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.confirm_inner_note_admission(uuid, uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.confirm_inner_note_admission(uuid, uuid, timestamptz) TO lina_app;

-- Releases an unconsumed claim after a failed or held-back reply so the note remains eligible.
CREATE FUNCTION memory.release_inner_note_admission(
    p_note_id uuid,
    p_claim_token uuid
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to release inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to release inner note admission'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_claim_token IS NULL THEN
        RETURN false;
    END IF;
    UPDATE memory.inner_notes
    SET admission_claim_token = NULL,
        admission_claim_turn_id = NULL,
        admission_claimed_at = NULL,
        revision = revision + 1
    WHERE note_id = p_note_id
      AND agent_id = v_agent
      AND holder = v_holder
      AND state IN ('held', 'released')
      AND admission_claim_token = p_claim_token;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.release_inner_note_admission(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.release_inner_note_admission(uuid, uuid) TO lina_app;

CREATE FUNCTION memory.remove_inner_notes_for_message(
    p_message_id bigint
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_count integer := 0;
BEGIN
    DELETE FROM memory.inner_notes
    WHERE source_message_id = p_message_id;
    GET DIAGNOSTICS v_count = ROW_COUNT;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION memory.remove_inner_notes_for_message(bigint) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.withdraw_inner_notes_for_message(
    p_message_id bigint,
    p_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_count integer := 0;
BEGIN
    -- Withdraw unconditionally whenever the content-change trigger fires so corrections made in the
    -- same transaction (where PostgreSQL keeps the same xmin) still invalidate dependent notes.
    UPDATE memory.inner_notes
    SET state = 'withdrawn',
        felt = '',
        plain_unsaid = '',
        held = '',
        admission_claim_token = NULL,
        admission_claim_turn_id = NULL,
        admission_claimed_at = NULL,
        withdrawn_at = v_at,
        revision = revision + 1
    WHERE source_message_id = p_message_id
      AND state <> 'withdrawn';
    GET DIAGNOSTICS v_count = ROW_COUNT;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_inner_notes_for_message(bigint, timestamptz) FROM PUBLIC, lina_app;

-- Distinct trigger names on talk.messages so this migration never collides with 0346 or 0358.
CREATE FUNCTION talk.inner_notes_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_inner_notes_for_message(NEW.message_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_notes_on_message_forget() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_notes_remove_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.inner_notes_on_message_forget();

CREATE FUNCTION talk.inner_notes_on_message_delete() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_inner_notes_for_message(OLD.message_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_notes_on_message_delete() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_notes_remove_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    EXECUTE FUNCTION talk.inner_notes_on_message_delete();

CREATE FUNCTION talk.inner_notes_on_message_correction() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_inner_notes_for_message(NEW.message_id, now());
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_notes_on_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_notes_withdraw_on_message_correction
    AFTER UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content AND NEW.forgotten_at IS NULL)
    EXECUTE FUNCTION talk.inner_notes_on_message_correction();
