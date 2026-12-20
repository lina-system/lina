-- The prompt cache of each conversation request (lina#20). A row of the usage ledger now keeps the conversation its
-- turn belonged to, since a ledger row outlives the turn it measured, and what the gateway reported of the request's
-- prompt cache. A cache break is read from these rows, the usage beside them and the compactions below; no break,
-- alert or setting is stored here.
-- NULL means not known, never zero or none: a row of a call outside a conversation, and every row written before this
-- migration. No row is added and no existing row is changed.
-- A conversation also keeps when each compaction placed a summary in its prefix, written by the same update that
-- places it, so the next request of the conversation names the compaction even after a failed turn or a restart. A
-- conversation from before this migration has none.
-- Rollback: DROP TRIGGER conversations_compacted ON talk.conversations; DROP FUNCTION talk.conversations_compacted();
--     ALTER TABLE talk.conversations DROP COLUMN compacted_at;
--     DROP INDEX public.model_calls_conversation_cache_time; ALTER TABLE public.model_calls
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

-- A placement leaves the conversation not stale with a summary or a turn boundary it did not have, or clears `stale`.
ALTER TABLE talk.conversations ADD COLUMN compacted_at timestamptz[] NOT NULL DEFAULT '{}';
CREATE FUNCTION talk.conversations_compacted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.compacted_at := NEW.compacted_at || clock_timestamp();
    RETURN NEW;
END $$;
CREATE TRIGGER conversations_compacted BEFORE UPDATE OF summary, after_turn, stale ON talk.conversations FOR EACH ROW
    WHEN (NOT NEW.stale AND (OLD.stale OR NEW.summary IS DISTINCT FROM OLD.summary
        OR NEW.after_turn IS DISTINCT FROM OLD.after_turn))
    EXECUTE FUNCTION talk.conversations_compacted();
