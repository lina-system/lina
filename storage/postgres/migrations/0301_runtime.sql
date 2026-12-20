ALTER TABLE goals.runs
    ADD COLUMN started_runtime jsonb,
    ADD COLUMN started_scope jsonb,
    ADD COLUMN runtime_offer jsonb,
    ADD COLUMN start_accepted boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT accepted_runtime CHECK (NOT start_accepted OR started_runtime IS NOT NULL);
