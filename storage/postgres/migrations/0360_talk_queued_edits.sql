-- Atomic edit holds for queued owner messages and event propagation for talk.messages updates/deletes (lina#679).
-- PG 15 compatible; zero destructive DDL; leaves talk.recover_turns() unchanged.

CREATE TABLE talk.queued_edits (
    edit_id text PRIMARY KEY CHECK (char_length(edit_id) BETWEEN 1 AND 128),
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    turn_id uuid NOT NULL,
    message_uid text NOT NULL,
    state text NOT NULL CHECK (state IN ('held', 'saved', 'cancelled')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    finished_at timestamptz,
    UNIQUE (edit_id, agent_id),
    FOREIGN KEY (turn_id, agent_id)
        REFERENCES talk.turns (turn_id, agent_id) ON DELETE CASCADE,
    FOREIGN KEY (conversation_id, agent_id)
        REFERENCES talk.conversations (conversation_id, agent_id) ON DELETE CASCADE,
    CHECK ((state = 'held') = (finished_at IS NULL))
);

CREATE UNIQUE INDEX queued_edits_one_held_per_turn
    ON talk.queued_edits (turn_id) WHERE state = 'held';
CREATE INDEX queued_edits_agent_message
    ON talk.queued_edits (agent_id, message_uid);

ALTER TABLE talk.queued_edits FORCE ROW LEVEL SECURITY;

GRANT SELECT, INSERT, UPDATE ON talk.queued_edits TO lina_app;

-- Propagate forget/edit/delete of agent and core talk.messages rows over public.events
-- so clients following GET /api/lina/events refresh out-of-window references promptly.
CREATE OR REPLACE FUNCTION talk.messages_emit_event()
    RETURNS trigger
    LANGUAGE plpgsql
    SECURITY DEFINER
    SET search_path TO 'pg_catalog'
AS $$
DECLARE
    target_agent text;
BEGIN
    IF TG_OP = 'DELETE' THEN
        target_agent := OLD.agent_id;
    ELSE
        target_agent := NEW.agent_id;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
    INSERT INTO public.events (source, kind, id)
    VALUES ('talk', 'message', target_agent);
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END $$;

REVOKE ALL ON FUNCTION talk.messages_emit_event() FROM PUBLIC;

CREATE TRIGGER messages_emit_event_on_update
    AFTER UPDATE OF forgotten_at, content ON talk.messages
    FOR EACH ROW
    WHEN (
        NEW.agent_id IS NOT NULL
        AND NEW.source IN ('agent', 'core')
        AND (
            (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
            OR OLD.content IS DISTINCT FROM NEW.content
        )
    )
    EXECUTE FUNCTION talk.messages_emit_event();

CREATE TRIGGER messages_emit_event_on_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    WHEN (OLD.agent_id IS NOT NULL AND OLD.source IN ('agent', 'core'))
    EXECUTE FUNCTION talk.messages_emit_event();
