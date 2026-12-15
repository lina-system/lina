-- Only new scheduled occurrences have dispatch evidence. Existing and manual fires keep NULL.
-- Rollback: restore the matching pre-upgrade database and server together. A turnless fire
-- cannot be represented by the earlier NOT NULL turn_id contract.
ALTER TABLE public.routines
    ADD COLUMN check_script text,
    ADD COLUMN routine_revision bigint NOT NULL DEFAULT 1;

ALTER TABLE public.fires
    ALTER COLUMN turn_id DROP NOT NULL,
    ADD COLUMN dispatch text,
    ADD COLUMN check_id uuid UNIQUE,
    ADD COLUMN check_deadline timestamptz,
    ADD COLUMN routine_revision bigint,
    DROP CONSTRAINT fire_outcome,
    ADD CONSTRAINT fire_outcome CHECK (
        CASE WHEN outcome IS NULL THEN reason IS NULL
             WHEN outcome IN ('quiet', 'skipped_by_check') THEN reason IS NULL
             WHEN outcome = 'failed' THEN reason IS NOT NULL AND btrim(reason) <> ''
             ELSE false END),
    ADD CONSTRAINT fire_dispatch CHECK (
        (check_id IS NULL) = (check_deadline IS NULL) AND
        (dispatch IS NULL) = (routine_revision IS NULL) AND
        (outcome IS NOT DISTINCT FROM 'skipped_by_check') = (dispatch IS NOT DISTINCT FROM 'skipped') AND
        CASE WHEN dispatch IS NULL THEN turn_id IS NOT NULL AND check_id IS NULL
             WHEN dispatch IN ('checking', 'cancelled', 'skipped') THEN
                 turn_id IS NULL AND check_id IS NOT NULL AND NOT quiet AND (dispatch = 'skipped' OR outcome IS NULL)
             WHEN dispatch IN ('queued', 'started', 'ended') THEN turn_id IS NOT NULL
             ELSE false END);
CREATE UNIQUE INDEX fires_checking ON public.fires (routine_id) WHERE dispatch = 'checking';
CREATE INDEX fires_queued ON public.fires (routine_id) WHERE dispatch = 'queued';

-- The fire and its turn leave the queue in the same transaction, including stops before launch.
CREATE FUNCTION talk.routine_dispatch() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    failed_routine uuid;
BEGIN
    UPDATE public.fires SET dispatch = CASE WHEN NEW.state = 'running' THEN 'started' ELSE 'ended' END
    WHERE turn_id = NEW.turn_id AND dispatch IN ('queued', 'started');
    IF NEW.state = 'failed' THEN
        UPDATE public.fires SET outcome = 'failed', reason = 'The routine turn failed.'
        WHERE turn_id = NEW.turn_id AND check_id IS NOT NULL AND NOT quiet AND outcome IS NULL
        RETURNING routine_id INTO failed_routine;
        IF failed_routine IS NOT NULL THEN
            PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
            INSERT INTO public.events (source, kind, id) VALUES ('goals', 'routine', failed_routine::text);
        END IF;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.routine_dispatch() FROM PUBLIC;
CREATE TRIGGER routine_dispatch AFTER UPDATE OF state ON talk.turns
    FOR EACH ROW WHEN (OLD.state IN ('queued', 'running') AND OLD.state <> NEW.state)
    EXECUTE FUNCTION talk.routine_dispatch();

CREATE FUNCTION talk.pending_routine(t talk.turns) RETURNS boolean
    LANGUAGE sql STABLE AS $$
    SELECT t.state = 'queued' AND t.ended_at IS NULL AND EXISTS (
        SELECT FROM public.fires f JOIN public.routines r USING (routine_id)
        JOIN talk.messages m ON m.turn_id = f.turn_id
        WHERE f.turn_id = t.turn_id AND f.dispatch = 'queued' AND f.outcome IS NULL AND NOT f.quiet
            AND r.keeper = t.agent_id AND r.conversation_id = t.conversation_id AND r.job IS NULL
            AND m.uid = 'agent:' || t.agent_id || ':' || replace(t.turn_id::text, '-', '')
            AND m.agent_id = t.agent_id AND m.conversation_id = t.conversation_id::text
            AND m.role = 'user' AND m.speaker = 'gateway')
$$;
REVOKE ALL ON FUNCTION talk.pending_routine(talk.turns) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.pending_routine(talk.turns) TO lina_app;

CREATE OR REPLACE FUNCTION talk.recover_turns()
 RETURNS void
 LANGUAGE sql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog'
AS $function$
    UPDATE talk.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running') AND NOT talk.pending_routine(turns);
    WITH unknown AS (
        UPDATE talk.tool_calls SET state = 'unknown' WHERE state = 'staged'
        RETURNING conversation_id, call_id, agent_id, turn_id, tool_name, writes
    ), outcome (content) AS (
        VALUES ('{"code":"outcome_unknown","error":"No result was recorded for this call before its turn ended, so it may or may not have run. It is not run again. Check the current state before you call the tool again."}'::text)
    )
    INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    SELECT 'agent:' || agent_id || ':' || replace(gen_random_uuid()::text, '-', ''), 'agent', agent_id,
           conversation_id::text, conversation_id::text, turn_id, 'tool', 'agent', content,
           encode(sha256(convert_to(content, 'UTF8')), 'hex'), now(), call_id, tool_name
    FROM unknown, outcome WHERE writes AND tool_name IS NOT NULL
    ORDER BY turn_id, call_id $function$
;
