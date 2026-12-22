-- Record requested vs observed pause state alongside the run's claim generation.
-- Rollback: ALTER TABLE goals.runs DROP CONSTRAINT runs_pause_state_coherent,
--     DROP COLUMN pause_confirmed_at, DROP COLUMN pause_requested_at,
--     DROP COLUMN pause_claim_generation, DROP COLUMN pause_observed, DROP COLUMN pause_wanted;
ALTER TABLE goals.runs
    ADD COLUMN pause_wanted text CHECK (pause_wanted IN ('stopped')),
    ADD COLUMN pause_observed text CHECK (pause_observed IN ('running', 'unknown', 'stopped')),
    ADD COLUMN pause_claim_generation bigint CHECK (pause_claim_generation >= 0),
    ADD COLUMN pause_requested_at timestamptz,
    ADD COLUMN pause_confirmed_at timestamptz,
    ADD CONSTRAINT runs_pause_state_coherent CHECK (
        (
            pause_wanted IS NULL
            AND pause_observed IS NULL
            AND pause_claim_generation IS NULL
            AND pause_requested_at IS NULL
            AND pause_confirmed_at IS NULL
        )
        OR (
            pause_wanted IS NOT NULL
            AND pause_observed IS NOT NULL
            AND pause_claim_generation IS NOT NULL
            AND pause_requested_at IS NOT NULL
            AND ((pause_observed = 'stopped') = (pause_confirmed_at IS NOT NULL))
        )
    );
