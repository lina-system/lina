-- A later message of the person is not appraised while an earlier one still waits for its appraisal (lina#568). A first try
-- that failed comes due again after the later message, so without this the later one, such as "I was joking", was read
-- before the message it is about. A job has at most max_attempts tries and then is failed, so it cannot hold back the
-- later ones for good. Jobs of goals and timers wait for nothing.
-- Only the condition with NOT and EXISTS is new. The rest is the function of 0376.
-- Rollback: run the CREATE FUNCTION statement of 0376 for this function as CREATE OR REPLACE.

CREATE OR REPLACE FUNCTION memory.claim_next_inner_deriver_job(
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
      AND NOT (j.event_kind = 'message' AND EXISTS (
          SELECT FROM memory.inner_deriver_jobs AS e
          WHERE e.agent_id = v_agent
            AND e.person_id = v_person
            AND e.holder = v_holder
            AND e.event_kind = 'message'
            AND e.state IN ('queued', 'claimed')
            AND e.source_message_id < j.source_message_id
      ))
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
