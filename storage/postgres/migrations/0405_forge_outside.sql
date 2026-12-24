-- The copy of a Forge repository to an outside Git host, and the checks asked for one candidate there (lina#1139).
-- goals.forge_sync_refs holds one row for each outside ref the copy pushed or was refused. remote is the outside
-- address without its sign-in, name the ref there and source the Forge's ref it copies. commit is the object the copy
-- last put there, and ours says that the copy made the ref and nobody else moved it since: only such a branch is ever
-- deleted outside. refused is why the last push of the ref did not go through, in the core's words.
-- goals.forge_ci_requests holds one row for each attempt to have an outside workflow check a merge candidate.
-- 'recorded' was never sent. 'sending' was sent, or may have been, and is never sent again: the provider is asked which
-- run it started. 'attached' names that run. 'failed' started on another commit. A deliberate rerun is a new row with
-- the next attempt and a branch and commit of its own, so no result of one attempt is read for another.
-- Rollback: DROP TABLE goals.forge_ci_requests, goals.forge_sync_refs;
CREATE TABLE goals.forge_sync_refs (
    remote text NOT NULL,
    name text NOT NULL,
    source text NOT NULL,
    commit text,
    ours boolean NOT NULL,
    refused text,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (remote, name)
);

CREATE TABLE goals.forge_ci_requests (
    request_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    repo text NOT NULL,
    api text NOT NULL,
    workflow text NOT NULL,
    base text NOT NULL,
    base_tip text NOT NULL,
    head text NOT NULL,
    tree text NOT NULL,
    attempt integer NOT NULL CHECK (attempt > 0),
    branch text NOT NULL,
    commit text,
    state text NOT NULL DEFAULT 'recorded' CHECK (state IN ('recorded', 'sending', 'attached', 'failed')),
    provider_run bigint,
    provider_attempt integer,
    detail text,
    requested_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    asked_at timestamptz,
    UNIQUE (api, run_id, base_tip, head, attempt),
    UNIQUE (api, branch),
    CHECK (state = 'recorded' OR (commit IS NOT NULL AND sent_at IS NOT NULL)),
    CHECK (state <> 'attached' OR (provider_run IS NOT NULL AND provider_attempt IS NOT NULL))
);
CREATE INDEX forge_ci_requests_open ON goals.forge_ci_requests (api) WHERE state IN ('recorded', 'sending');

GRANT SELECT, INSERT, UPDATE ON goals.forge_sync_refs TO lina_app;
GRANT SELECT, INSERT, UPDATE ON goals.forge_ci_requests TO lina_app;
