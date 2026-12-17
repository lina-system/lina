-- Forge review evidence survives a shortened display and a replaced branch (lina#1643).
-- A ticket is issued once, under the goals lock, in verdict order. The prepared pair
-- survives loss of the transaction that records the push. Cancellation never deletes it.
-- Rollback: DROP TABLE goals.forge_queue, goals.forge_decisions;
CREATE TABLE goals.forge_decisions (
    decision bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    head text NOT NULL,
    author text NOT NULL,
    criteria jsonb,
    base_tip text,
    automated_review boolean,
    findings jsonb,
    paths text[],
    linked_issue boolean,
    dev_green boolean,
    manifesto_freeze boolean,
    cancelled boolean NOT NULL DEFAULT false,
    at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX forge_decisions_by_run ON goals.forge_decisions (run_id, decision);

CREATE TABLE goals.forge_queue (
    ticket bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    run_id uuid NOT NULL UNIQUE REFERENCES goals.runs (run_id),
    base_tip text,
    candidate text,
    CHECK ((candidate IS NULL) = (base_tip IS NULL))
);

GRANT SELECT, INSERT ON goals.forge_decisions TO lina_app;
GRANT SELECT, INSERT, UPDATE ON goals.forge_queue TO lina_app;
