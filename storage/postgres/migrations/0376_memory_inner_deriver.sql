-- Inner deriver durable queue, source cursor, event-scheduled timers, and explicit correction
-- withdrawal routines (lina#568).
-- Stores no conversation text and no numeric score or strength column. Writes go solely through
-- SECURITY DEFINER routines under strict per-agent and holder RLS; direct lina_app DML is revoked.
-- Forgetting or deleting a cited message removes dependent queue/timer rows (and withdraws
-- dependent world.bond_events on delete for parity with 0358). Correcting a cited message
-- withdraws dependent jobs and cancels dependent timers even inside the same transaction.
-- Rollback: DROP TRIGGER bonds_withdraw_on_message_delete ON talk.messages;
--     DROP TRIGGER inner_deriver_withdraw_on_message_correction ON talk.messages;
--     DROP TRIGGER inner_deriver_remove_on_message_delete ON talk.messages;
--     DROP TRIGGER inner_deriver_remove_on_message_forget ON talk.messages;
--     DROP FUNCTION talk.bonds_on_message_delete(),
--         talk.inner_deriver_on_message_correction(),
--         talk.inner_deriver_on_message_delete(),
--         talk.inner_deriver_on_message_forget(),
--         talk.inner_message_belongs_to(text, text, bigint),
--         world.bond_lock_pair(text),
--         world.bond_withdraw_for_correction(text, bigint, timestamptz),
--         memory.withdraw_inner_for_correction(text, bigint, timestamptz),
--         memory.withdraw_inner_deriver_for_message(bigint, timestamptz),
--         memory.remove_inner_deriver_for_message(bigint),
--         memory.fire_due_inner_deriver_timers(text, timestamptz),
--         memory.cancel_inner_deriver_timers_by_kind(text, text, timestamptz),
--         memory.cancel_inner_deriver_timer(text, text, timestamptz),
--         memory.schedule_inner_deriver_timer(text, text, text, bigint, text, timestamptz),
--         memory.withdraw_inner_deriver_job(uuid, uuid, timestamptz),
--         memory.fail_inner_deriver_job(uuid, uuid, uuid, text, integer, timestamptz),
--         memory.complete_inner_deriver_job(uuid, uuid, text, uuid, uuid, uuid, timestamptz),
--         memory.claim_next_inner_deriver_job(text, timestamptz, integer),
--         memory.advance_inner_deriver_cursor(text, text, bigint),
--         memory.clear_inner_deriver_rescan(text, bigint, text),
--         memory.enqueue_inner_deriver_job(text, text, text, bigint, text, uuid, text, text, timestamptz, date, timestamptz, integer);
--     DROP TABLE memory.inner_deriver_timers,
--         memory.inner_deriver_cursors,
--         memory.inner_deriver_jobs;

-- Locks a talk.messages row FOR UPDATE and checks that it belongs to the calling agent and holder
-- (even if its content was not edited, for explicit reading corrections such as "I was joking").
-- FOR UPDATE conflicts with FOR SHARE used by appraisal commits so corrections serialize cleanly.
CREATE FUNCTION talk.inner_message_belongs_to(
    p_agent_id text,
    p_holder text,
    p_message_id bigint
) RETURNS boolean
    LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF p_message_id IS NULL OR p_agent_id IS NULL OR p_holder IS NULL THEN
        RETURN false;
    END IF;
    PERFORM 1
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id
      AND m.holder = p_holder
    FOR UPDATE;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION talk.inner_message_belongs_to(text, text, bigint) FROM PUBLIC, lina_app;

-- Created in schema memory so the DDL event trigger (0206) enables and forces agent RLS.
-- Zero conversation text and zero numeric score or strength columns live here.
CREATE TABLE memory.inner_deriver_jobs (
    job_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (public.lina_valid_holder(holder)),
    episode_key text NOT NULL CHECK (memory.inner_valid_text(episode_key, false, 200)),
    source_kind text NOT NULL CHECK (source_kind IN ('message', 'goal', 'timer')),
    source_message_id bigint,
    source_revision text,
    source_goal_id uuid,
    source_timer_key text,
    event_kind text NOT NULL
        CHECK (event_kind IN ('message', 'goal_ended', 'no_answer', 'after_gap')),
    occurred_at timestamptz NOT NULL,
    observed_on date NOT NULL,
    due_at timestamptz NOT NULL DEFAULT now(),
    state text NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'claimed', 'done', 'failed', 'withdrawn')),
    claim_token uuid,
    claim_expires_at timestamptz,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts integer NOT NULL DEFAULT 3 CHECK (max_attempts BETWEEN 1 AND 10),
    last_error text CHECK (last_error IS NULL OR memory.inner_valid_text(last_error, false, 240)),
    activity_id uuid,
    last_request_id uuid,
    created_note_id uuid,
    created_bond_entry_id uuid,
    explicitly_corrected boolean NOT NULL DEFAULT false,
    needs_rescan boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz,
    withdrawn_at timestamptz,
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
    CHECK (num_nonnulls(claim_token, claim_expires_at) IN (0, 2)),
    CHECK ((state = 'claimed') = (claim_token IS NOT NULL)),
    CHECK ((state = 'done') = (completed_at IS NOT NULL)),
    CHECK ((state = 'withdrawn') = (withdrawn_at IS NOT NULL)),
    CHECK (
        state <> 'withdrawn'
        OR (created_note_id IS NULL AND created_bond_entry_id IS NULL AND last_error IS NULL)
    ),
    CHECK (NOT explicitly_corrected OR state = 'withdrawn'),
    CHECK (NOT needs_rescan OR (state = 'withdrawn' AND source_kind = 'message' AND NOT explicitly_corrected))
);

-- Deduplicates repeated observations across sessions, relays, or restatements while allowing a
-- freshly corrected revision to enqueue once the superseded job is withdrawn.
CREATE UNIQUE INDEX inner_deriver_jobs_active_episode
    ON memory.inner_deriver_jobs (agent_id, person_id, holder, episode_key)
    WHERE state <> 'withdrawn';
CREATE INDEX inner_deriver_jobs_due
    ON memory.inner_deriver_jobs (agent_id, person_id, holder, due_at, occurred_at, job_id)
    WHERE state IN ('queued', 'claimed');
CREATE INDEX inner_deriver_jobs_message_source
    ON memory.inner_deriver_jobs (source_message_id)
    WHERE source_message_id IS NOT NULL;
CREATE INDEX inner_deriver_jobs_needs_rescan
    ON memory.inner_deriver_jobs (agent_id, person_id, holder, source_message_id)
    WHERE needs_rescan;

REVOKE ALL ON memory.inner_deriver_jobs FROM PUBLIC, lina_app;
GRANT SELECT ON memory.inner_deriver_jobs TO lina_app;
ALTER POLICY lina_agent_rows ON memory.inner_deriver_jobs TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());
SELECT public.lina_apply_holder_rls('memory.inner_deriver_jobs'::regclass);

CREATE TABLE memory.inner_deriver_cursors (
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (public.lina_valid_holder(holder)),
    stream text NOT NULL CHECK (memory.inner_valid_text(stream, false, 64)),
    last_message_id bigint NOT NULL DEFAULT 0 CHECK (last_message_id >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (agent_id, person_id, holder, stream)
);

REVOKE ALL ON memory.inner_deriver_cursors FROM PUBLIC, lina_app;
GRANT SELECT ON memory.inner_deriver_cursors TO lina_app;
ALTER POLICY lina_agent_rows ON memory.inner_deriver_cursors TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());
SELECT public.lina_apply_holder_rls('memory.inner_deriver_cursors'::regclass);

CREATE TABLE memory.inner_deriver_timers (
    timer_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    person_id text NOT NULL DEFAULT 'owner' CHECK (btrim(person_id) <> ''),
    holder text NOT NULL DEFAULT public.lina_current_person()
        CHECK (public.lina_valid_holder(holder)),
    timer_kind text NOT NULL CHECK (timer_kind IN ('no_answer', 'mood_decay', 'after_gap')),
    timer_key text NOT NULL CHECK (memory.inner_valid_text(timer_key, false, 160)),
    source_message_id bigint,
    source_revision text,
    due_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'scheduled'
        CHECK (state IN ('scheduled', 'fired', 'cancelled')),
    resolved_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((source_message_id IS NULL) = (source_revision IS NULL)),
    CHECK (source_revision IS NULL OR btrim(source_revision) <> ''),
    CHECK ((state = 'scheduled') = (resolved_at IS NULL))
);

CREATE UNIQUE INDEX inner_deriver_timers_scheduled_key
    ON memory.inner_deriver_timers (agent_id, person_id, holder, timer_key)
    WHERE state = 'scheduled';
CREATE INDEX inner_deriver_timers_due
    ON memory.inner_deriver_timers (agent_id, person_id, holder, due_at)
    WHERE state = 'scheduled';
CREATE INDEX inner_deriver_timers_message_source
    ON memory.inner_deriver_timers (source_message_id)
    WHERE source_message_id IS NOT NULL;

REVOKE ALL ON memory.inner_deriver_timers FROM PUBLIC, lina_app;
GRANT SELECT ON memory.inner_deriver_timers TO lina_app;
ALTER POLICY lina_agent_rows ON memory.inner_deriver_timers TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());
SELECT public.lina_apply_holder_rls('memory.inner_deriver_timers'::regclass);

CREATE FUNCTION memory.enqueue_inner_deriver_job(
    p_person_id text,
    p_episode_key text,
    p_source_kind text,
    p_source_message_id bigint,
    p_source_revision text,
    p_source_goal_id uuid,
    p_source_timer_key text,
    p_event_kind text,
    p_occurred_at timestamptz,
    p_observed_on date,
    p_due_at timestamptz,
    p_max_attempts integer
) RETURNS TABLE (job_id uuid, inserted boolean)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_ep text := btrim(coalesce(p_episode_key, ''));
    v_rev text;
    v_timer text;
    v_job_id uuid;
    v_due timestamptz := coalesce(p_due_at, now());
    v_max integer := coalesce(p_max_attempts, 3);
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to enqueue inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to enqueue inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT memory.inner_valid_text(v_ep, false, 200) THEN
        RAISE EXCEPTION 'episode_key must be plain single-line text of 1..200 chars'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_event_kind NOT IN ('message', 'goal_ended', 'no_answer', 'after_gap') THEN
        RAISE EXCEPTION 'invalid inner deriver event_kind %', p_event_kind
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_max < 1 OR v_max > 10 THEN
        RAISE EXCEPTION 'max_attempts must be between 1 and 10'
            USING ERRCODE = 'check_violation';
    END IF;

    IF p_source_kind = 'message' THEN
        v_rev := NULLIF(btrim(p_source_revision), '');
        IF p_source_message_id IS NULL OR v_rev IS NULL
           OR p_source_goal_id IS NOT NULL OR p_source_timer_key IS NOT NULL
        THEN
            RAISE EXCEPTION 'message job requires message_id and source_revision only'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NOT talk.lock_inner_message_source(v_agent, v_holder, p_source_message_id, v_rev) THEN
            RAISE EXCEPTION 'stale, forgotten, or unauthorized source message %', p_source_message_id
                USING ERRCODE = 'check_violation';
        END IF;
        -- Never re-enqueue a message revision that the person explicitly corrected without editing.
        SELECT j.job_id INTO v_job_id
        FROM memory.inner_deriver_jobs AS j
        WHERE j.agent_id = v_agent
          AND j.person_id = v_person
          AND j.holder = v_holder
          AND j.source_kind = 'message'
          AND j.source_message_id = p_source_message_id
          AND j.source_revision = v_rev
          AND j.explicitly_corrected
        LIMIT 1;
        IF v_job_id IS NOT NULL THEN
            RETURN QUERY SELECT v_job_id, false;
            RETURN;
        END IF;
        -- Clearing needs_rescan while holding FOR SHARE on talk.messages avoids swallowing a
        -- concurrent edit, which will block until commit and then withdraw the new job.
        IF p_event_kind = 'message' THEN
            UPDATE memory.inner_deriver_jobs AS j
            SET needs_rescan = false
            WHERE j.agent_id = v_agent
              AND j.person_id = v_person
              AND j.holder = v_holder
              AND j.source_kind = 'message'
              AND j.source_message_id = p_source_message_id
              AND j.event_kind = 'message'
              AND j.needs_rescan;
        END IF;
    ELSIF p_source_kind = 'goal' THEN
        IF p_source_goal_id IS NULL
           OR p_source_message_id IS NOT NULL OR p_source_revision IS NOT NULL
           OR p_source_timer_key IS NOT NULL
        THEN
            RAISE EXCEPTION 'goal job requires goal_id only'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF p_source_kind = 'timer' THEN
        IF NOT memory.inner_valid_text(p_source_timer_key, false, 160)
           OR p_source_message_id IS NOT NULL OR p_source_revision IS NOT NULL
           OR p_source_goal_id IS NOT NULL
        THEN
            RAISE EXCEPTION 'timer job requires a plain timer key of 1..160 chars only'
                USING ERRCODE = 'check_violation';
        END IF;
        v_timer := btrim(p_source_timer_key);
    ELSE
        RAISE EXCEPTION 'invalid inner deriver source_kind %', p_source_kind
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO memory.inner_deriver_jobs (
        agent_id, person_id, holder, episode_key,
        source_kind, source_message_id, source_revision, source_goal_id, source_timer_key,
        event_kind, occurred_at, observed_on, due_at, max_attempts, activity_id
    ) VALUES (
        v_agent, v_person, v_holder, v_ep,
        p_source_kind, p_source_message_id, v_rev, p_source_goal_id, v_timer,
        p_event_kind, p_occurred_at, p_observed_on, v_due, v_max, gen_random_uuid()
    )
    ON CONFLICT (agent_id, person_id, holder, episode_key) WHERE state <> 'withdrawn'
    DO NOTHING
    RETURNING memory.inner_deriver_jobs.job_id INTO v_job_id;

    IF v_job_id IS NOT NULL THEN
        RETURN QUERY SELECT v_job_id, true;
        RETURN;
    END IF;

    SELECT j.job_id INTO v_job_id
    FROM memory.inner_deriver_jobs AS j
    WHERE j.agent_id = v_agent
      AND j.person_id = v_person
      AND j.holder = v_holder
      AND j.episode_key = v_ep
      AND j.state <> 'withdrawn';
    RETURN QUERY SELECT v_job_id, false;
END $$;
REVOKE ALL ON FUNCTION memory.enqueue_inner_deriver_job(text, text, text, bigint, text, uuid, text, text, timestamptz, date, timestamptz, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.enqueue_inner_deriver_job(text, text, text, bigint, text, uuid, text, text, timestamptz, date, timestamptz, integer) TO lina_app;

CREATE FUNCTION memory.clear_inner_deriver_rescan(
    p_person_id text,
    p_message_id bigint,
    p_expected_revision text
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_rev text := NULLIF(btrim(p_expected_revision), '');
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to clear inner deriver rescan'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to clear inner deriver rescan'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_rev IS NOT NULL
       AND NOT talk.lock_inner_message_source(v_agent, v_holder, p_message_id, v_rev)
    THEN
        RETURN false;
    END IF;
    UPDATE memory.inner_deriver_jobs AS j
    SET needs_rescan = false
    WHERE j.agent_id = v_agent
      AND j.person_id = v_person
      AND j.holder = v_holder
      AND j.source_kind = 'message'
      AND j.source_message_id = p_message_id
      AND j.needs_rescan;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.clear_inner_deriver_rescan(text, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.clear_inner_deriver_rescan(text, bigint, text) TO lina_app;

CREATE FUNCTION memory.advance_inner_deriver_cursor(
    p_person_id text,
    p_stream text,
    p_last_message_id bigint
) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_stream text := btrim(coalesce(p_stream, ''));
    v_cursor bigint;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to advance inner deriver cursor'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to advance inner deriver cursor'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT memory.inner_valid_text(v_stream, false, 64) THEN
        RAISE EXCEPTION 'cursor stream must be plain text of 1..64 chars'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_last_message_id IS NULL OR p_last_message_id < 0 THEN
        RAISE EXCEPTION 'cursor last_message_id must be non-negative'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO memory.inner_deriver_cursors (
        agent_id, person_id, holder, stream, last_message_id, updated_at
    ) VALUES (
        v_agent, v_person, v_holder, v_stream, p_last_message_id, now()
    )
    ON CONFLICT (agent_id, person_id, holder, stream)
    DO UPDATE SET
        last_message_id = greatest(memory.inner_deriver_cursors.last_message_id, excluded.last_message_id),
        updated_at = now()
    RETURNING memory.inner_deriver_cursors.last_message_id INTO v_cursor;

    RETURN v_cursor;
END $$;
REVOKE ALL ON FUNCTION memory.advance_inner_deriver_cursor(text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.advance_inner_deriver_cursor(text, text, bigint) TO lina_app;

-- Atomically claims the next due job, reclaiming expired leases so interrupted calls resume cleanly
-- under the same activity_id. Expired jobs that already exhausted max_attempts become failed.
CREATE FUNCTION memory.claim_next_inner_deriver_job(
    p_person_id text,
    p_now timestamptz,
    p_lease_secs integer
) RETURNS TABLE (
    job_id uuid,
    episode_key text,
    source_kind text,
    source_message_id bigint,
    source_revision text,
    source_goal_id uuid,
    source_timer_key text,
    event_kind text,
    occurred_at timestamptz,
    observed_on date,
    claim_token uuid,
    activity_id uuid,
    attempts integer,
    max_attempts integer
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_now timestamptz := coalesce(p_now, now());
    v_lease integer := coalesce(p_lease_secs, 120);
    v_target uuid;
    v_token uuid;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to claim inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to claim inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_lease < 1 THEN
        RAISE EXCEPTION 'lease seconds must be positive'
            USING ERRCODE = 'check_violation';
    END IF;

    UPDATE memory.inner_deriver_jobs AS j
    SET state = 'failed',
        claim_token = NULL,
        claim_expires_at = NULL,
        last_error = coalesce(j.last_error, 'claim expired after max attempts'),
        updated_at = v_now
    WHERE j.agent_id = v_agent
      AND j.person_id = v_person
      AND j.holder = v_holder
      AND j.state = 'claimed'
      AND j.claim_expires_at <= v_now
      AND j.attempts >= j.max_attempts;

    SELECT j.job_id INTO v_target
    FROM memory.inner_deriver_jobs AS j
    WHERE j.agent_id = v_agent
      AND j.person_id = v_person
      AND j.holder = v_holder
      AND j.attempts < j.max_attempts
      AND (
          (j.state = 'queued' AND j.due_at <= v_now)
          OR (j.state = 'claimed' AND j.claim_expires_at <= v_now)
      )
    ORDER BY j.due_at ASC, j.occurred_at ASC, j.job_id ASC
    FOR UPDATE SKIP LOCKED
    LIMIT 1;

    IF v_target IS NULL THEN
        RETURN;
    END IF;

    v_token := gen_random_uuid();
    RETURN QUERY
    UPDATE memory.inner_deriver_jobs AS j
    SET state = 'claimed',
        claim_token = v_token,
        claim_expires_at = v_now + make_interval(secs => v_lease),
        attempts = j.attempts + 1,
        activity_id = coalesce(j.activity_id, gen_random_uuid()),
        updated_at = v_now
    WHERE j.job_id = v_target
    RETURNING
        j.job_id,
        j.episode_key,
        j.source_kind,
        j.source_message_id,
        j.source_revision,
        j.source_goal_id,
        j.source_timer_key,
        j.event_kind,
        j.occurred_at,
        j.observed_on,
        j.claim_token,
        j.activity_id,
        j.attempts,
        j.max_attempts;
END $$;
REVOKE ALL ON FUNCTION memory.claim_next_inner_deriver_job(text, timestamptz, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.claim_next_inner_deriver_job(text, timestamptz, integer) TO lina_app;

-- Commits job completion only if claim_token matches and any cited message is still live at its
-- expected revision. Returning false lets the caller roll back inner_notes and bond writes together.
CREATE FUNCTION memory.complete_inner_deriver_job(
    p_job_id uuid,
    p_claim_token uuid,
    p_expected_revision text,
    p_request_id uuid,
    p_note_id uuid,
    p_bond_entry_id uuid,
    p_now timestamptz
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_now timestamptz := coalesce(p_now, now());
    v_job memory.inner_deriver_jobs%ROWTYPE;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to complete inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to complete inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_claim_token IS NULL THEN
        RETURN false;
    END IF;

    SELECT * INTO v_job
    FROM memory.inner_deriver_jobs AS j
    WHERE j.job_id = p_job_id
      AND j.agent_id = v_agent
      AND j.holder = v_holder
      AND j.state = 'claimed'
      AND j.claim_token = p_claim_token;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    -- Lock talk.messages before updating inner_deriver_jobs to match trigger lock ordering.
    IF v_job.source_kind = 'message' THEN
        IF v_job.source_revision IS DISTINCT FROM NULLIF(btrim(p_expected_revision), '') THEN
            RETURN false;
        END IF;
        IF NOT talk.lock_inner_message_source(
            v_agent, v_holder, v_job.source_message_id, v_job.source_revision
        ) THEN
            RETURN false;
        END IF;
    END IF;

    UPDATE memory.inner_deriver_jobs AS j
    SET state = 'done',
        claim_token = NULL,
        claim_expires_at = NULL,
        last_error = NULL,
        last_request_id = coalesce(p_request_id, j.last_request_id),
        created_note_id = p_note_id,
        created_bond_entry_id = p_bond_entry_id,
        completed_at = v_now,
        updated_at = v_now
    WHERE j.job_id = p_job_id
      AND j.agent_id = v_agent
      AND j.holder = v_holder
      AND j.state = 'claimed'
      AND j.claim_token = p_claim_token;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.complete_inner_deriver_job(uuid, uuid, text, uuid, uuid, uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.complete_inner_deriver_job(uuid, uuid, text, uuid, uuid, uuid, timestamptz) TO lina_app;

-- Records a failed or invalid attempt: keeps the event queued until attempts reach max_attempts.
CREATE FUNCTION memory.fail_inner_deriver_job(
    p_job_id uuid,
    p_claim_token uuid,
    p_request_id uuid,
    p_error text,
    p_retry_after_secs integer,
    p_now timestamptz
) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_now timestamptz := coalesce(p_now, now());
    v_retry integer := greatest(0, coalesce(p_retry_after_secs, 30));
    v_err text := coalesce(NULLIF(btrim(p_error), ''), 'appraisal failed');
    v_state text;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to fail inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to fail inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_claim_token IS NULL THEN
        RETURN NULL;
    END IF;
    IF NOT memory.inner_valid_text(v_err, false, 240) THEN
        RAISE EXCEPTION 'last_error must be plain single-line text of 1..240 chars'
            USING ERRCODE = 'check_violation';
    END IF;

    UPDATE memory.inner_deriver_jobs AS j
    SET state = CASE WHEN j.attempts >= j.max_attempts THEN 'failed' ELSE 'queued' END,
        claim_token = NULL,
        claim_expires_at = NULL,
        due_at = CASE WHEN j.attempts >= j.max_attempts THEN j.due_at ELSE v_now + make_interval(secs => v_retry) END,
        last_request_id = coalesce(p_request_id, j.last_request_id),
        last_error = v_err,
        updated_at = v_now
    WHERE j.job_id = p_job_id
      AND j.agent_id = v_agent
      AND j.holder = v_holder
      AND j.state = 'claimed'
      AND j.claim_token = p_claim_token
    RETURNING j.state INTO v_state;
    RETURN v_state;
END $$;
REVOKE ALL ON FUNCTION memory.fail_inner_deriver_job(uuid, uuid, uuid, text, integer, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.fail_inner_deriver_job(uuid, uuid, uuid, text, integer, timestamptz) TO lina_app;

CREATE FUNCTION memory.withdraw_inner_deriver_job(
    p_job_id uuid,
    p_claim_token uuid,
    p_now timestamptz
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_now timestamptz := coalesce(p_now, now());
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to withdraw inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to withdraw inner deriver job'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_claim_token IS NULL THEN
        RETURN false;
    END IF;
    UPDATE memory.inner_deriver_jobs AS j
    SET state = 'withdrawn',
        claim_token = NULL,
        claim_expires_at = NULL,
        created_note_id = NULL,
        created_bond_entry_id = NULL,
        last_error = NULL,
        completed_at = NULL,
        withdrawn_at = v_now,
        updated_at = v_now
    WHERE j.job_id = p_job_id
      AND j.agent_id = v_agent
      AND j.holder = v_holder
      AND j.state = 'claimed'
      AND j.claim_token = p_claim_token;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_inner_deriver_job(uuid, uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.withdraw_inner_deriver_job(uuid, uuid, timestamptz) TO lina_app;

CREATE FUNCTION memory.schedule_inner_deriver_timer(
    p_person_id text,
    p_timer_kind text,
    p_timer_key text,
    p_source_message_id bigint,
    p_source_revision text,
    p_due_at timestamptz
) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_key text := btrim(coalesce(p_timer_key, ''));
    v_rev text := NULLIF(btrim(p_source_revision), '');
    v_timer_id uuid;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to schedule inner deriver timer'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to schedule inner deriver timer'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_timer_kind NOT IN ('no_answer', 'mood_decay', 'after_gap') THEN
        RAISE EXCEPTION 'invalid inner deriver timer_kind %', p_timer_kind
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT memory.inner_valid_text(v_key, false, 160) THEN
        RAISE EXCEPTION 'timer_key must be plain single-line text of 1..160 chars'
            USING ERRCODE = 'check_violation';
    END IF;
    IF (p_source_message_id IS NULL) <> (v_rev IS NULL) THEN
        RAISE EXCEPTION 'timer source_message_id and source_revision must be set together'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_message_id IS NOT NULL THEN
        IF NOT talk.lock_inner_message_source(v_agent, v_holder, p_source_message_id, v_rev) THEN
            RAISE EXCEPTION 'stale, forgotten, or unauthorized source message %', p_source_message_id
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;

    INSERT INTO memory.inner_deriver_timers (
        agent_id, person_id, holder, timer_kind, timer_key,
        source_message_id, source_revision, due_at
    ) VALUES (
        v_agent, v_person, v_holder, p_timer_kind, v_key,
        p_source_message_id, v_rev, p_due_at
    )
    ON CONFLICT (agent_id, person_id, holder, timer_key) WHERE state = 'scheduled'
    DO NOTHING
    RETURNING timer_id INTO v_timer_id;

    IF v_timer_id IS NULL THEN
        SELECT t.timer_id INTO v_timer_id
        FROM memory.inner_deriver_timers AS t
        WHERE t.agent_id = v_agent
          AND t.person_id = v_person
          AND t.holder = v_holder
          AND t.timer_key = v_key
          AND t.state = 'scheduled';
    END IF;
    RETURN v_timer_id;
END $$;
REVOKE ALL ON FUNCTION memory.schedule_inner_deriver_timer(text, text, text, bigint, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.schedule_inner_deriver_timer(text, text, text, bigint, text, timestamptz) TO lina_app;

CREATE FUNCTION memory.cancel_inner_deriver_timer(
    p_person_id text,
    p_timer_key text,
    p_now timestamptz
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_now timestamptz := coalesce(p_now, now());
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to cancel inner deriver timer'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to cancel inner deriver timer'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.inner_deriver_timers AS t
    SET state = 'cancelled',
        resolved_at = v_now
    WHERE t.agent_id = v_agent
      AND t.person_id = v_person
      AND t.holder = v_holder
      AND t.timer_key = btrim(coalesce(p_timer_key, ''))
      AND t.state = 'scheduled';
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.cancel_inner_deriver_timer(text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.cancel_inner_deriver_timer(text, text, timestamptz) TO lina_app;

CREATE FUNCTION memory.cancel_inner_deriver_timers_by_kind(
    p_person_id text,
    p_timer_kind text,
    p_now timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_now timestamptz := coalesce(p_now, now());
    v_count integer := 0;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to cancel inner deriver timers'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to cancel inner deriver timers'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.inner_deriver_timers AS t
    SET state = 'cancelled',
        resolved_at = v_now
    WHERE t.agent_id = v_agent
      AND t.person_id = v_person
      AND t.holder = v_holder
      AND t.timer_kind = p_timer_kind
      AND t.state = 'scheduled';
    GET DIAGNOSTICS v_count = ROW_COUNT;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION memory.cancel_inner_deriver_timers_by_kind(text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.cancel_inner_deriver_timers_by_kind(text, text, timestamptz) TO lina_app;

CREATE FUNCTION memory.fire_due_inner_deriver_timers(
    p_person_id text,
    p_now timestamptz
) RETURNS TABLE (
    timer_id uuid,
    timer_kind text,
    timer_key text,
    source_message_id bigint,
    source_revision text,
    due_at timestamptz
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_now timestamptz := coalesce(p_now, now());
    v_cand record;
    v_fire_ids uuid[] := '{}'::uuid[];
    v_stale_ids uuid[] := '{}'::uuid[];
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to fire inner deriver timers'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to fire inner deriver timers'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    -- Lock any cited talk.messages rows in ascending message_id order BEFORE locking timer rows so
    -- concurrent message edits/forgets always acquire locks in the exact same order (no deadlock).
    FOR v_cand IN
        SELECT t.timer_id, t.source_message_id, t.source_revision
        FROM memory.inner_deriver_timers AS t
        WHERE t.agent_id = v_agent
          AND t.person_id = v_person
          AND t.holder = v_holder
          AND t.state = 'scheduled'
          AND t.due_at <= v_now
        ORDER BY t.source_message_id ASC NULLS LAST, t.timer_id ASC
    LOOP
        IF v_cand.source_message_id IS NULL
           OR talk.lock_inner_message_source(
               v_agent, v_holder, v_cand.source_message_id, v_cand.source_revision
           )
        THEN
            v_fire_ids := array_append(v_fire_ids, v_cand.timer_id);
        ELSE
            v_stale_ids := array_append(v_stale_ids, v_cand.timer_id);
        END IF;
    END LOOP;

    -- Cancel stale-source timers (e.g. metadata-only xmin updates) so they stop being permanently due.
    IF cardinality(v_stale_ids) > 0 THEN
        UPDATE memory.inner_deriver_timers AS t
        SET state = 'cancelled',
            resolved_at = v_now
        WHERE t.timer_id = ANY(v_stale_ids)
          AND t.agent_id = v_agent
          AND t.person_id = v_person
          AND t.holder = v_holder
          AND t.state = 'scheduled';
    END IF;

    IF cardinality(v_fire_ids) = 0 THEN
        RETURN;
    END IF;

    RETURN QUERY
    WITH picked AS (
        SELECT t.timer_id
        FROM memory.inner_deriver_timers AS t
        WHERE t.timer_id = ANY(v_fire_ids)
          AND t.agent_id = v_agent
          AND t.person_id = v_person
          AND t.holder = v_holder
          AND t.state = 'scheduled'
          AND t.due_at <= v_now
        ORDER BY t.due_at ASC, t.timer_id ASC
        FOR UPDATE SKIP LOCKED
    )
    UPDATE memory.inner_deriver_timers AS t
    SET state = 'fired',
        resolved_at = v_now
    FROM picked
    WHERE t.timer_id = picked.timer_id
    RETURNING
        t.timer_id,
        t.timer_kind,
        t.timer_key,
        t.source_message_id,
        t.source_revision,
        t.due_at;
END $$;
REVOKE ALL ON FUNCTION memory.fire_due_inner_deriver_timers(text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.fire_due_inner_deriver_timers(text, timestamptz) TO lina_app;

CREATE FUNCTION memory.remove_inner_deriver_for_message(
    p_message_id bigint
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_jobs integer := 0;
    v_timers integer := 0;
BEGIN
    DELETE FROM memory.inner_deriver_jobs
    WHERE source_message_id = p_message_id;
    GET DIAGNOSTICS v_jobs = ROW_COUNT;

    DELETE FROM memory.inner_deriver_timers
    WHERE source_message_id = p_message_id;
    GET DIAGNOSTICS v_timers = ROW_COUNT;

    RETURN v_jobs + v_timers;
END $$;
REVOKE ALL ON FUNCTION memory.remove_inner_deriver_for_message(bigint) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.withdraw_inner_deriver_for_message(
    p_message_id bigint,
    p_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_jobs integer := 0;
    v_timers integer := 0;
BEGIN
    -- Withdraw unconditionally on content change so same-transaction edits (which keep xmin)
    -- still invalidate queued or in-flight appraisals.
    UPDATE memory.inner_deriver_jobs
    SET state = 'withdrawn',
        claim_token = NULL,
        claim_expires_at = NULL,
        created_note_id = NULL,
        created_bond_entry_id = NULL,
        last_error = NULL,
        completed_at = NULL,
        explicitly_corrected = false,
        needs_rescan = (event_kind = 'message'),
        withdrawn_at = v_at,
        updated_at = v_at
    WHERE source_message_id = p_message_id
      AND (
          state <> 'withdrawn'
          OR explicitly_corrected
          OR (event_kind = 'message' AND NOT needs_rescan)
      );
    GET DIAGNOSTICS v_jobs = ROW_COUNT;

    UPDATE memory.inner_deriver_timers
    SET state = 'cancelled',
        resolved_at = v_at
    WHERE source_message_id = p_message_id
      AND state = 'scheduled';
    GET DIAGNOSTICS v_timers = ROW_COUNT;

    RETURN v_jobs + v_timers;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_inner_deriver_for_message(bigint, timestamptz) FROM PUBLIC, lina_app;

-- Withdraws notes, jobs, and timers resting on a specific message after an explicit correction
-- (such as "I was joking"), even when talk.messages.content itself was not edited.
CREATE FUNCTION memory.withdraw_inner_for_correction(
    p_person_id text,
    p_message_id bigint,
    p_at timestamptz
) RETURNS TABLE (
    visible boolean,
    withdrawn_notes integer,
    withdrawn_jobs integer,
    cancelled_timers integer
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_at timestamptz := coalesce(p_at, now());
    v_notes integer := 0;
    v_jobs integer := 0;
    v_timers integer := 0;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent context required to withdraw inner state for correction'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder required to withdraw inner state for correction'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT talk.inner_message_belongs_to(v_agent, v_holder, p_message_id) THEN
        RETURN QUERY SELECT false, 0, 0, 0;
        RETURN;
    END IF;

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
    WHERE agent_id = v_agent
      AND person_id = v_person
      AND holder = v_holder
      AND source_message_id = p_message_id
      AND state <> 'withdrawn';
    GET DIAGNOSTICS v_notes = ROW_COUNT;

    UPDATE memory.inner_deriver_jobs
    SET state = 'withdrawn',
        claim_token = NULL,
        claim_expires_at = NULL,
        created_note_id = NULL,
        created_bond_entry_id = NULL,
        last_error = NULL,
        completed_at = NULL,
        explicitly_corrected = true,
        needs_rescan = false,
        withdrawn_at = v_at,
        updated_at = v_at
    WHERE agent_id = v_agent
      AND person_id = v_person
      AND holder = v_holder
      AND source_message_id = p_message_id
      AND (state <> 'withdrawn' OR NOT explicitly_corrected OR needs_rescan);
    GET DIAGNOSTICS v_jobs = ROW_COUNT;

    UPDATE memory.inner_deriver_timers
    SET state = 'cancelled',
        resolved_at = v_at
    WHERE agent_id = v_agent
      AND person_id = v_person
      AND holder = v_holder
      AND source_message_id = p_message_id
      AND state = 'scheduled';
    GET DIAGNOSTICS v_timers = ROW_COUNT;

    RETURN QUERY SELECT true, v_notes, v_jobs, v_timers;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_inner_for_correction(text, bigint, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.withdraw_inner_for_correction(text, bigint, timestamptz) TO lina_app;

-- Acquires the (agent_id, person_id) bond advisory lock (matching 0358_world_bonds.sql) so callers
-- checking a bond revision before world.bond_apply_event serialize cleanly against concurrent writes.
CREATE FUNCTION world.bond_lock_pair(
    p_person_id text
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent scope is required'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(v_agent || E'\x1f' || v_person, 179));
END $$;
REVOKE ALL ON FUNCTION world.bond_lock_pair(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_lock_pair(text) TO lina_app;

-- Withdraws active bond events citing a corrected message and deterministically replays surviving
-- events with no second appraisal. Does not touch memory.inner_notes.
CREATE FUNCTION world.bond_withdraw_for_correction(
    p_person_id text,
    p_message_id bigint,
    p_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_person text := coalesce(NULLIF(btrim(p_person_id), ''), 'owner');
    v_at timestamptz := coalesce(p_at, now());
    v_count integer := 0;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' THEN
        RAISE EXCEPTION 'agent scope is required'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_holder IS NULL THEN
        RAISE EXCEPTION 'active person holder is required'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT talk.inner_message_belongs_to(v_agent, v_holder, p_message_id) THEN
        RAISE EXCEPTION 'unauthorized or unknown source message %', p_message_id
            USING ERRCODE = 'check_violation';
    END IF;

    PERFORM pg_advisory_xact_lock(hashtextextended(v_agent || E'\x1f' || v_person, 179));

    UPDATE world.bond_events
    SET state = 'withdrawn',
        withdrawn_at = v_at
    WHERE agent_id = v_agent
      AND person_id = v_person
      AND message_id = p_message_id
      AND state = 'active';
    GET DIAGNOSTICS v_count = ROW_COUNT;

    IF v_count > 0 THEN
        PERFORM world.bond_recompute(v_agent, v_person, v_at, NULL, NULL, NULL);
    END IF;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.bond_withdraw_for_correction(text, bigint, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_withdraw_for_correction(text, bigint, timestamptz) TO lina_app;

-- Distinct trigger names on talk.messages so this migration never collides with 0346, 0358, or 0370.
CREATE FUNCTION talk.inner_deriver_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_inner_deriver_for_message(NEW.message_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_deriver_on_message_forget() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_deriver_remove_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.inner_deriver_on_message_forget();

CREATE FUNCTION talk.inner_deriver_on_message_delete() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_inner_deriver_for_message(OLD.message_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_deriver_on_message_delete() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_deriver_remove_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    EXECUTE FUNCTION talk.inner_deriver_on_message_delete();

CREATE FUNCTION talk.inner_deriver_on_message_correction() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_inner_deriver_for_message(NEW.message_id, now());
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_deriver_on_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_deriver_withdraw_on_message_correction
    AFTER UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content AND NEW.forgotten_at IS NULL)
    EXECUTE FUNCTION talk.inner_deriver_on_message_correction();

-- Closes the hard-delete parity gap with 0370 so deleted messages also withdraw world.bond_events.
CREATE FUNCTION talk.bonds_on_message_delete() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.bond_withdraw_message_sources(ARRAY[OLD.message_id], now());
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.bonds_on_message_delete() FROM PUBLIC, lina_app;
CREATE TRIGGER bonds_withdraw_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    EXECUTE FUNCTION talk.bonds_on_message_delete();
