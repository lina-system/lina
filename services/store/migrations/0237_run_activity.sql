-- Node time orders neither retries nor notifications. The core marks receipt and delivery on its clock.
ALTER TABLE goals.runs
    ADD COLUMN activity_at timestamptz,
    ADD COLUMN activity_notified_at timestamptz;

CREATE TABLE goals.run_activity (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    seq bigint NOT NULL CHECK (seq > 0),
    kind text NOT NULL CHECK (kind IN ('step', 'file', 'command', 'test', 'source', 'subagent', 'retry', 'text', 'usage', 'end')),
    data jsonb NOT NULL CHECK (jsonb_typeof(data) = 'object'),
    at timestamptz NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE UNIQUE INDEX run_activity_message ON goals.run_activity (run_id, (data->>'message')) WHERE kind = 'text';
GRANT SELECT, INSERT, UPDATE ON goals.run_activity TO lina_app;
