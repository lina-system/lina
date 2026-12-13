-- A node's proof (lina#1032): the owner asks one node to run a pinned, harmless check, and the node reports it. A pass
-- dates the node's proof in `proven_at`; a failed or timed-out probe clears it. A probe opens no goal, task or to-do.
-- Rollback: DROP TABLE public.node_probes; ALTER TABLE public.nodes DROP COLUMN proven_at;

ALTER TABLE public.nodes ADD COLUMN proven_at timestamptz;

-- `tools` pins the tools whose version the node checks, as the node reported them when the probe was asked. A probe
-- is open while `ended_at` is NULL and counts as timed out once `deadline_at` passes, whoever notices first.
-- `reason` is one short code the node sends, never free text.
CREATE TABLE public.node_probes (
    probe_id uuid PRIMARY KEY,
    node_id uuid NOT NULL REFERENCES public.nodes (node_id),
    tools text[] NOT NULL,
    state text NOT NULL DEFAULT 'asked' CHECK (state IN ('asked', 'given', 'passed', 'failed', 'timed_out')),
    reason text CHECK (reason ~ '^[a-z0-9_:.-]{1,64}$'),
    elapsed_ms bigint CHECK (elapsed_ms >= 0),
    asked_at timestamptz NOT NULL DEFAULT now(),
    deadline_at timestamptz NOT NULL,
    ended_at timestamptz,
    CHECK ((state IN ('asked', 'given')) = (ended_at IS NULL)),
    CHECK ((state = 'failed') = (reason IS NOT NULL))
);
CREATE UNIQUE INDEX node_probes_one_open ON public.node_probes (node_id) WHERE ended_at IS NULL;

GRANT SELECT, INSERT, UPDATE ON public.node_probes TO lina_app;
