-- Recovery tells the model that a call cut off with its core may have run (lina#1427). A staged call names its tool
-- and says whether it may have an effect, so recovery writes the row the stop path writes: each call left staged
-- that may have had an effect gets a tool row with the outcome_unknown error; a call that only reads gets none.
-- A row staged before this migration may have an effect too, but names no tool, so it gets no row.
ALTER TABLE memory.tool_calls
    ADD COLUMN tool_name text,
    ADD COLUMN writes boolean NOT NULL DEFAULT false;

-- A core that starts holds the one core lock, so a staged call belongs to a core that died. The content is the text
-- of OUTCOME_UNKNOWN in crates/lina-core/src/round.rs, and the uid has the shape of the core's own (turn::uid).
CREATE OR REPLACE FUNCTION memory.recover_turns() RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running');
    WITH unknown AS (
        UPDATE memory.tool_calls SET state = 'unknown' WHERE state = 'staged'
        RETURNING conversation_id, call_id, agent_id, turn_id, tool_name, writes
    ), outcome (content) AS (
        VALUES ('{"code":"outcome_unknown","error":"No result was recorded for this call before its turn ended, so it may or may not have run. It is not run again. Check the current state before you call the tool again."}'::text)
    )
    INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    SELECT 'agent:' || agent_id || ':' || replace(gen_random_uuid()::text, '-', ''), 'agent', agent_id,
           conversation_id::text, conversation_id::text, turn_id, 'tool', 'agent', content,
           encode(sha256(convert_to(content, 'UTF8')), 'hex'), now(), call_id, tool_name
    FROM unknown, outcome WHERE writes AND tool_name IS NOT NULL
    ORDER BY turn_id, call_id $$;
