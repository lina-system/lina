-- A task says what it needs from a machine (lina#1602): `own`, the planning agent's needs, and `joined`, the needs the
-- match reads. `{}` needs nothing, so the tasks that were there go to any machine.
ALTER TABLE work.tasks ADD COLUMN needs jsonb NOT NULL DEFAULT '{}';

-- The one match of a task's joined needs against a machine's facts, read by the claim and by the no_machine rule. A
-- need left out asks nothing; a fact left out is not had. Memory compares as numeric, which holds every u64 either
-- side sends, so no value raises and fails the claim of every other run.
CREATE FUNCTION work.machine_has(facts jsonb, needs jsonb) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (needs->>'os' IS NULL OR needs->>'os' = facts->>'os')
       AND coalesce((needs->>'memory')::numeric, 0) <= coalesce((facts->>'memory')::numeric, 0)
       AND coalesce(facts->'permissions', '[]') @> coalesce(needs->'permissions', '[]')
       AND (NOT coalesce((needs->>'steady')::boolean, false) OR coalesce((facts->>'steady')::boolean, false))
       AND (NOT coalesce((needs->>'fast_link')::boolean, false) OR coalesce((facts->>'fast_link')::boolean, false)) $$;
