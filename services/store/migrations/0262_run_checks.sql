CREATE TABLE goals.run_checks (
    run_id uuid PRIMARY KEY REFERENCES goals.runs (run_id),
    check_id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    node_id uuid NOT NULL REFERENCES public.nodes (node_id),
    end_claim uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('command', 'file', 'url')),
    fingerprint text NOT NULL CHECK (fingerprint ~ '^[0-9a-f]{64}$'),
    head text CHECK (head ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    requested_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    deadline timestamptz NOT NULL,
    observation jsonb,
    observed_at timestamptz,
    CHECK ((observation IS NULL) = (observed_at IS NULL)),
    CHECK (jsonb_typeof(observation) = 'object' AND octet_length(observation::text) <= 4096)
);

GRANT SELECT, INSERT, UPDATE (observation, observed_at) ON goals.run_checks TO lina_app;
