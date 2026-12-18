-- A check belongs to one run, target revision (which owns the policy), stage and tree.
-- Rollback: DROP TABLE goals.forge_jobs, goals.forge_offers;
CREATE TABLE goals.forge_offers (
    node_id uuid PRIMARY KEY,
    platform text NOT NULL,
    seen_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, UPDATE ON goals.forge_offers TO lina_app;

CREATE TABLE goals.forge_jobs (
    run_id uuid NOT NULL REFERENCES goals.runs,
    tip text NOT NULL,
    head text NOT NULL,
    tree text NOT NULL,
    candidate boolean NOT NULL,
    name text NOT NULL,
    platform text NOT NULL,
    command text NOT NULL,
    pack bytea,
    queued_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    node_id uuid,
    claim uuid UNIQUE,
    deadline timestamptz,
    status text NOT NULL DEFAULT 'waiting'
        CHECK (status IN ('waiting','running','passed','failed','flaky','obsolete')),
    logs text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (run_id, tip, head, tree, candidate, name)
);
CREATE INDEX forge_jobs_waiting ON goals.forge_jobs (platform, candidate DESC, queued_at)
    WHERE status IN ('waiting','running');
GRANT SELECT, INSERT, UPDATE ON goals.forge_jobs TO lina_app;
