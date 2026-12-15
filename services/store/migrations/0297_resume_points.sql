ALTER TABLE goals.runs
    ADD COLUMN claim_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN resume_pins jsonb,
    ADD COLUMN resume_revision bigint,
    ADD COLUMN restored_claim uuid;

CREATE TABLE goals.resume_points (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    revision bigint NOT NULL CHECK (revision > 0),
    parent_revision bigint,
    claim_generation bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('staging','committed','discarded','invalid')),
    pins jsonb NOT NULL,
    activity_after bigint NOT NULL,
    confirmed_keys jsonb NOT NULL,
    proof_refs jsonb NOT NULL,
    progress_ref text,
    pending_usage_ids uuid[] NOT NULL,
    digest text NOT NULL,
    pair jsonb,
    PRIMARY KEY (run_id, revision),
    UNIQUE (run_id, claim_generation),
    FOREIGN KEY (run_id, parent_revision) REFERENCES goals.resume_points (run_id, revision),
    CHECK (revision = coalesce(parent_revision, 0) + 1),
    CHECK (state <> 'committed' OR pair IS NOT NULL)
);
GRANT SELECT, INSERT, UPDATE ON goals.resume_points TO lina_app;
