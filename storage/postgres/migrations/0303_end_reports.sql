CREATE TABLE goals.end_reports (
    run_id uuid NOT NULL REFERENCES goals.runs(run_id),
    node_id uuid NOT NULL,
    claim uuid NOT NULL,
    generation bigint NOT NULL,
    digest text NOT NULL,
    state text NOT NULL CHECK (state IN ('pending','recorded','unknown','cancelled')),
    payload bytea,
    reason text,
    registered_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(run_id, claim),
    UNIQUE(run_id, generation),
    CHECK ((state IN ('pending','unknown')) = (payload IS NOT NULL)),
    CHECK ((state='unknown') = (reason IS NOT NULL))
);
CREATE INDEX pending_reports ON goals.end_reports(registered_at) WHERE state='pending';
GRANT SELECT, INSERT, UPDATE ON goals.end_reports TO lina_app;
