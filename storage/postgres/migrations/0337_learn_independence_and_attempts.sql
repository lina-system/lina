-- Aggregate learning independence per session and persist in-flight review attempts (lina#1127).
-- Rollback: restore learning.has_independent_pair from 0278, drop learning.finish_review, and drop
-- learning.review_queue.attempt_review_id.

-- True when unshown evidence for p_agent_id contains two sessions whose combined citation sets
-- each include a source the other session never cited and whose combined subjects do not overlap.
CREATE OR REPLACE FUNCTION learning.has_independent_pair(p_agent_id text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH unshown AS (
        SELECT session_id, sources, subjects
        FROM learning.evidence
        WHERE agent_id = p_agent_id
          AND shown_in_review_id IS NULL
    ),
    session_sources AS (
        SELECT u.session_id, array_agg(DISTINCT s.src) AS sources
        FROM unshown AS u
        CROSS JOIN LATERAL unnest(u.sources) AS s(src)
        GROUP BY u.session_id
    ),
    session_subjects AS (
        SELECT u.session_id, array_agg(DISTINCT subj.val) AS subjects
        FROM unshown AS u
        CROSS JOIN LATERAL unnest(u.subjects) AS subj(val)
        GROUP BY u.session_id
    ),
    sessions AS (
        SELECT src.session_id, src.sources, subj.subjects
        FROM session_sources AS src
        JOIN session_subjects AS subj USING (session_id)
    )
    SELECT EXISTS (
        SELECT 1
        FROM sessions AS a
        JOIN sessions AS b
          ON b.session_id > a.session_id
        WHERE NOT (a.subjects && b.subjects)
          AND EXISTS (SELECT 1 FROM unnest(a.sources) AS s WHERE NOT (s = ANY(b.sources)))
          AND EXISTS (SELECT 1 FROM unnest(b.sources) AS s WHERE NOT (s = ANY(a.sources)))
    );
END;

-- Tracks the persisted learning.reviews attempt row while a model call is in flight so a crash
-- before settle still enforces cooldown, daily cap, and single-use evidence reservation.
ALTER TABLE learning.review_queue
    ADD COLUMN attempt_review_id uuid REFERENCES learning.reviews (review_id) ON DELETE SET NULL;

-- Finalize an unfinished review attempt owned by the caller's active queue claim without granting
-- lina_app direct UPDATE privileges on learning.reviews. If evidence withdrawal already rewrote
-- the attempt while the call was in flight, preserve that deferred withdrawal verbatim.
CREATE FUNCTION learning.finish_review(
    p_queue_id bigint,
    p_claim uuid,
    p_review_id uuid,
    p_status text,
    p_reason_code text,
    p_evidence jsonb,
    p_rationale text,
    p_finding jsonb,
    p_finished_at timestamptz
) RETURNS TABLE (
    status text,
    reason_code text,
    evidence jsonb,
    rationale text,
    finding jsonb,
    started_at timestamptz
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_updated learning.reviews%ROWTYPE;
BEGIN
    PERFORM 1
    FROM learning.review_queue AS q
    WHERE q.queue_id = p_queue_id
      AND q.agent_id = v_agent
      AND q.claim IS NOT DISTINCT FROM p_claim
      AND q.attempt_review_id = p_review_id
      AND q.settled_at IS NULL
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;

    UPDATE learning.reviews AS r
    SET status = CASE WHEN r.reason_code = 'evidence_withdrawn' THEN r.status ELSE p_status END,
        reason_code = CASE WHEN r.reason_code = 'evidence_withdrawn' THEN r.reason_code ELSE p_reason_code END,
        evidence = CASE
            WHEN r.reason_code = 'evidence_withdrawn' OR p_evidence IS NULL THEN r.evidence
            ELSE p_evidence
        END,
        rationale = CASE WHEN r.reason_code = 'evidence_withdrawn' THEN r.rationale ELSE p_rationale END,
        finding = CASE WHEN r.reason_code = 'evidence_withdrawn' THEN r.finding ELSE p_finding END,
        finished_at = p_finished_at
    WHERE r.review_id = p_review_id
      AND r.agent_id = v_agent
      AND r.finished_at IS NULL
    RETURNING r.* INTO v_updated;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    UPDATE learning.review_queue
    SET claim = NULL,
        attempt_review_id = NULL,
        review_id = p_review_id,
        settled_at = p_finished_at
    WHERE queue_id = p_queue_id
      AND agent_id = v_agent;

    RETURN QUERY
    SELECT v_updated.status,
           v_updated.reason_code,
           v_updated.evidence,
           v_updated.rationale,
           v_updated.finding,
           v_updated.started_at;
END $$;
REVOKE ALL ON FUNCTION learning.finish_review(bigint, uuid, uuid, text, text, jsonb, text, jsonb, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.finish_review(bigint, uuid, uuid, text, text, jsonb, text, jsonb, timestamptz) TO lina_app;
