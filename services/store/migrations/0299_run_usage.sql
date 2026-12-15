CREATE TABLE goals.run_usage (
    run_id uuid PRIMARY KEY REFERENCES goals.runs (run_id),
    class_key text NOT NULL CHECK (btrim(class_key) <> '' AND octet_length(class_key) <= 256),
    peak_anon_mib integer NOT NULL CHECK (peak_anon_mib >= 0),
    cpu_secs double precision NOT NULL CHECK (cpu_secs >= 0 AND cpu_secs < 'Infinity'),
    wall_secs double precision NOT NULL CHECK (wall_secs > 0 AND wall_secs < 'Infinity'),
    finished_at timestamptz NOT NULL DEFAULT statement_timestamp()
);

CREATE INDEX run_usage_class ON goals.run_usage (class_key, finished_at DESC, run_id);
GRANT SELECT, INSERT ON goals.run_usage TO lina_app;
