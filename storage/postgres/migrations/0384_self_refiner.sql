-- The self refiner (lina#96): its switch for each agent, off until the owner turns it on, and its purpose in the usage
-- ledger.
-- Rollback only when no self rows remain:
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
