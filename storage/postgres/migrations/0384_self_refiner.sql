-- The self refiner (lina#96): its switch for each agent, off until the owner turns it on, and its purpose in the usage
-- ledger.
-- Rollback only when no self rows remain:
--     DROP FUNCTION world.on_since();
--     ALTER TABLE world.agents DROP COLUMN self_refiner;
--     ALTER TABLE public.model_calls DROP CONSTRAINT model_calls_purpose_check,
--         ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
--             'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
--             'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review', 'intake',
--             'ask'
--         ));

ALTER TABLE world.agents ADD COLUMN self_refiner boolean NOT NULL DEFAULT false;

ALTER TABLE public.model_calls
    DROP CONSTRAINT model_calls_purpose_check,
    ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review', 'intake',
        'ask', 'self'
    ));

-- When World was last turned on, or NULL while it is off. It keeps the engine_state lock until commit, and a writer
-- calls it before it locks message and World rows (lock order of 0345).
CREATE FUNCTION world.on_since() RETURNS timestamptz
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN s.enabled THEN coalesce(s.resumed_at, s.toggled_at) END
    FROM world.engine_state AS s
    WHERE s.singleton = 1
    FOR UPDATE;
$$;
REVOKE ALL ON FUNCTION world.on_since() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.on_since() TO lina_app;
