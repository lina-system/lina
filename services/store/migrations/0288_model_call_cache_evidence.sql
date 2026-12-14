-- The prompt cache of each conversation request (lina#20). A row of the usage ledger now keeps the conversation its
-- turn belonged to, since a ledger row outlives the turn it measured, and what the gateway reported of the request's
-- prompt cache with the core events seen since the stream's previous request. A cache break is read from these rows
-- and the usage beside them; no break, alert or setting is stored here.
-- NULL means not known, never zero or none: a row of a call outside a conversation, and every row written before this
-- migration. No row is added and no existing row is changed.
-- Rollback: DROP INDEX public.model_calls_conversation_cache_time; ALTER TABLE public.model_calls
--     DROP CONSTRAINT model_calls_cache_evidence_check, DROP CONSTRAINT model_calls_conversation_check,
--     DROP COLUMN cache_evidence, DROP COLUMN conversation_id;

ALTER TABLE public.model_calls
    ADD COLUMN conversation_id uuid,
    ADD COLUMN cache_evidence jsonb,
    ADD CONSTRAINT model_calls_conversation_check
        CHECK (conversation_id IS NULL OR (turn_id IS NOT NULL AND purpose IN ('turn', 'goal_turn', 'subagent'))),
    ADD CONSTRAINT model_calls_cache_evidence_check
        CHECK (cache_evidence IS NULL OR (conversation_id IS NOT NULL AND jsonb_typeof(cache_evidence) = 'object'));

-- A day's read walks each conversation stream in time order and looks back for the stream's previous request.
CREATE INDEX model_calls_conversation_cache_time
    ON public.model_calls (agent_id, conversation_id, purpose, started_at)
    WHERE conversation_id IS NOT NULL;
