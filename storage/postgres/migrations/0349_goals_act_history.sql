-- Append-only attempt history and persisted read-back state for outward acts (lina#165).
-- `goals.acts` remains one current row per (task_id, key); `goals.act_attempts` keeps every
-- attempt with its predecessor, claim generation, decision, opaque account/destination/request
-- references, lookup metadata, and evidence without rewriting earlier uncertain attempts when a
-- person requests a retry or a later attempt begins.
-- Rollback: DROP TABLE goals.act_attempts; ALTER TABLE goals.acts DROP COLUMN evidence_ref,
--     DROP COLUMN next_read_at, DROP COLUMN read_deadline, DROP COLUMN read_limit,
--     DROP COLUMN read_count, DROP COLUMN lookup_method, DROP COLUMN outcome_source,
--     DROP COLUMN request_ref, DROP COLUMN destination_ref, DROP COLUMN account_ref;

SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0));

ALTER TABLE goals.acts
    ADD COLUMN account_ref text,
    ADD COLUMN destination_ref text,
    ADD COLUMN request_ref text,
    ADD COLUMN outcome_source text CHECK (
        outcome_source IS NULL OR outcome_source IN (
            'worker_report', 'receiver_proof', 'owner_confirmation', 'retry_request'
        )
    ),
    ADD COLUMN lookup_method text,
    ADD COLUMN read_count integer NOT NULL DEFAULT 0 CHECK (read_count >= 0),
    ADD COLUMN read_limit integer NOT NULL DEFAULT 3 CHECK (read_limit > 0),
    ADD COLUMN read_deadline timestamptz,
    ADD COLUMN next_read_at timestamptz,
    ADD COLUMN evidence_ref text;

UPDATE goals.acts SET
    outcome_source = CASE
        WHEN state = 'done' AND result = 'the person said it was done' THEN 'owner_confirmation'
        WHEN state = 'done' AND result = 'the core read that it took effect' THEN 'receiver_proof'
        WHEN state = 'failed' AND read_at IS NOT NULL AND result = 'the person said to do it again'
            THEN 'retry_request'
        WHEN state = 'failed' AND result = 'the core read that it did not happen' THEN 'receiver_proof'
        WHEN state IN ('done', 'failed', 'outcome_unknown') AND result IS NOT NULL THEN 'worker_report'
    END,
    read_count = CASE WHEN read_at IS NOT NULL THEN 1 ELSE 0 END;

CREATE TABLE goals.act_attempts (
    attempt_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    act_id uuid NOT NULL REFERENCES goals.acts (act_id),
    attempt integer NOT NULL CHECK (attempt > 0),
    predecessor_attempt integer CHECK (predecessor_attempt IS NULL OR predecessor_attempt > 0),
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    claim_generation bigint NOT NULL DEFAULT 0 CHECK (claim_generation >= 0),
    state text NOT NULL CHECK (state IN ('started', 'done', 'failed', 'outcome_unknown')),
    outcome_source text CHECK (
        outcome_source IS NULL OR outcome_source IN (
            'worker_report', 'receiver_proof', 'owner_confirmation', 'retry_request'
        )
    ),
    decision text,
    result text,
    account_ref text,
    destination_ref text,
    request_ref text,
    lookup_method text,
    read_count integer NOT NULL DEFAULT 0 CHECK (read_count >= 0),
    read_limit integer NOT NULL DEFAULT 3 CHECK (read_limit > 0),
    read_deadline timestamptz,
    next_read_at timestamptz,
    evidence_ref text,
    started_at timestamptz NOT NULL DEFAULT now(),
    state_at timestamptz NOT NULL DEFAULT now(),
    read_at timestamptz,
    retry_requested_at timestamptz,
    retry_requested_by text,
    UNIQUE (act_id, attempt),
    CHECK (predecessor_attempt IS NULL OR predecessor_attempt < attempt)
);
CREATE INDEX act_attempts_run ON goals.act_attempts (run_id) WHERE state = 'started';
CREATE INDEX act_attempts_unknown ON goals.act_attempts (coalesce(next_read_at, state_at))
    WHERE state = 'outcome_unknown' AND read_at IS NULL;
GRANT SELECT, INSERT, UPDATE ON goals.act_attempts TO lina_app;

INSERT INTO goals.act_attempts (
    act_id, attempt, predecessor_attempt, run_id, claim_generation, state,
    outcome_source, decision, result, read_count, read_limit, started_at,
    state_at, read_at, retry_requested_at, retry_requested_by
)
SELECT
    a.act_id,
    a.attempt,
    NULL,
    a.run_id,
    coalesce(r.claim_generation, 0),
    CASE
        WHEN a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = 'the person said to do it again'
            THEN 'outcome_unknown'
        ELSE a.state
    END,
    CASE
        WHEN a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = 'the person said to do it again'
            THEN NULL
        ELSE a.outcome_source
    END,
    CASE
        WHEN a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = 'the person said to do it again'
            THEN 'retry_requested_by_person'
        WHEN a.state = 'done' AND a.result = 'the person said it was done'
            THEN 'confirmed_done_by_person'
    END,
    a.result,
    a.read_count,
    a.read_limit,
    a.created_at,
    a.state_at,
    a.read_at,
    CASE
        WHEN a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = 'the person said to do it again'
            THEN a.state_at
    END,
    CASE
        WHEN a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = 'the person said to do it again'
            THEN 'person'
    END
FROM goals.acts a
LEFT JOIN goals.runs r USING (run_id)
ON CONFLICT (act_id, attempt) DO NOTHING;
