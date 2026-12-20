-- A batch run waits for a GPU (lina#1604): a run whose task's joined needs have `gpu_memory` holds one GPU of its
-- machine, by its index there. Null for every other run.
ALTER TABLE work.runs ADD COLUMN gpu bigint;

-- The match gains `gpu_memory`: the machine offers a GPU that large, busy or not. The no_machine rule reads this; the
-- claim also asks work.gpu_for for a free one.
CREATE OR REPLACE FUNCTION work.machine_has(facts jsonb, needs jsonb) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (needs->>'os' IS NULL OR needs->>'os' = facts->>'os')
       AND coalesce((needs->>'memory')::numeric, 0) <= coalesce((facts->>'memory')::numeric, 0)
       AND coalesce(facts->'permissions', '[]') @> coalesce(needs->'permissions', '[]')
       AND (NOT coalesce((needs->>'steady')::boolean, false) OR coalesce((facts->>'steady')::boolean, false))
       AND (NOT coalesce((needs->>'fast_link')::boolean, false) OR coalesce((facts->>'fast_link')::boolean, false))
       AND (needs->>'gpu_memory' IS NULL OR EXISTS (
            SELECT 1 FROM jsonb_array_elements(facts->'gpus') g
            WHERE (g->>'memory')::numeric >= (needs->>'gpu_memory')::numeric)) $$;

-- The GPU a batch run is given: of the machine's GPUs in `free`, the smallest that fits, so a large GPU is not spent
-- on a small job. Null when the needs ask for no GPU or none fits.
CREATE FUNCTION work.gpu_for(facts jsonb, needs jsonb, free bigint[]) RETURNS bigint
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (g->>'index')::bigint FROM jsonb_array_elements(facts->'gpus') g
    WHERE needs->>'gpu_memory' IS NOT NULL
      AND (g->>'index')::bigint = ANY (free)
      AND (g->>'memory')::numeric >= (needs->>'gpu_memory')::numeric
    ORDER BY (g->>'memory')::numeric, (g->>'index')::bigint
    LIMIT 1 $$;
