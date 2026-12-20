-- A revoked claim cannot authorize output. Keep only its digest for exit receipts.
-- Rollback: ALTER TABLE goals.runs DROP COLUMN exit_claim_hash, DROP COLUMN exit_confirmed;
ALTER TABLE goals.runs
    ADD COLUMN exit_claim_hash text,
    ADD COLUMN exit_confirmed boolean;

CREATE INDEX runs_awaiting_exit ON goals.runs (node_id) WHERE exit_claim_hash IS NOT NULL;
