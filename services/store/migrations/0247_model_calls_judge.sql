-- Rollback only when no judge rows remain. Keep the worker purpose from 0243.
--     ALTER TABLE public.model_calls DROP CONSTRAINT model_calls_purpose_check,
--         ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
--         'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
--         'subagent', 'comparison', 'index', 'search', 'probe', 'worker'));

ALTER TABLE public.model_calls
    DROP CONSTRAINT model_calls_purpose_check,
    ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge'
    ));
