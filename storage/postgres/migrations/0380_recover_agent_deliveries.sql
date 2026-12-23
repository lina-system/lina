-- A restart keeps the queued turn of an agent delivery nobody has read yet. talk.recover_turns() interrupted it before
-- the core reloaded unread deliveries, so the message was never delivered while its receipt said it was queued.
-- Rollback: restore talk.recover_turns() from 0356_talk_call_dispatch.sql.

CREATE OR REPLACE FUNCTION talk.recover_turns()
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog'
AS $function$
DECLARE
    v_turn_id uuid;
BEGIN
    UPDATE talk.turns AS t SET state = 'interrupted', ended_at = now()
    WHERE t.state IN ('queued', 'running') AND NOT talk.pending_routine(t)
      AND NOT (t.state = 'queued' AND EXISTS (
          SELECT FROM public.agent_deliveries AS d
          WHERE d.target_turn_id = t.turn_id AND d.target_agent = t.agent_id
            AND d.target_conversation = t.conversation_id
            AND d.state IN ('queued_next_turn', 'woke_session') AND d.read_at IS NULL));

    FOR v_turn_id IN
        SELECT DISTINCT turn_id FROM talk.tool_calls WHERE state = 'staged' ORDER BY turn_id
    LOOP
        PERFORM talk.settle_turn_calls(v_turn_id);
    END LOOP;
END $function$;
