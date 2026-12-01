-- The tool calls of the Rust core's rounds (lina#1215). A call is staged before its body starts and done once its
-- result is stored; a call left staged when its core died, or when its turn failed, is unknown: it may or may not
-- have run, so it never runs again. The result itself is the call's tool row in memory.messages. The call id comes
-- from the model, so it is unique within a conversation only. The table carries agent_id, so the store's event
-- trigger gives it row-level security (lina_agent_rows), and lina_app gets its rights from the schema's default
-- privileges.
CREATE TABLE memory.tool_calls (
    conversation_id uuid NOT NULL,
    call_id text NOT NULL,
    agent_id text NOT NULL,
    turn_id uuid NOT NULL,
    state text NOT NULL CHECK (state IN ('staged', 'done', 'unknown')),
    PRIMARY KEY (conversation_id, call_id),
    FOREIGN KEY (turn_id, agent_id) REFERENCES memory.turns (turn_id, agent_id)
);

-- A core that starts holds the one core lock, so a staged call belongs to a core that died.
CREATE OR REPLACE FUNCTION memory.recover_turns() RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running');
    UPDATE memory.tool_calls SET state = 'unknown' WHERE state = 'staged' $$;
