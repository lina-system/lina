-- The Forge's merge gate (lina#649).
-- goals.pull_request_checks.base_tip is the commit the base branch was at when a run's checks ran, so a result is bound
-- to the pair of commits it checked. Rows from before this migration name none and never count toward a merge.
-- goals.pull_request_merges holds what the core did with an approved head of a pull request, one row per head: merged
-- is the base's tip that holds the head (the merge commit the core made, or the tip that already held it), refused is
-- the core's reason for leaving the base as it was, and base_tip is the base's tip the head was checked against then.
-- A refused row is retried once the base moves, and a merged row is final.
-- Rollback: DROP TABLE goals.pull_request_merges; ALTER TABLE goals.pull_request_checks DROP COLUMN base_tip;
ALTER TABLE goals.pull_request_checks ADD COLUMN base_tip text CHECK (base_tip <> '');

CREATE TABLE goals.pull_request_merges (
    pull_request_id uuid NOT NULL REFERENCES goals.pull_requests (pull_request_id),
    head text NOT NULL CHECK (head <> ''),
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    base_tip text NOT NULL CHECK (base_tip <> ''),
    merged text CHECK (merged <> ''),
    refused text CHECK (refused <> ''),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (pull_request_id, head),
    CHECK ((merged IS NULL) <> (refused IS NULL))
);

GRANT SELECT, INSERT, UPDATE ON goals.pull_request_merges TO lina_app;
