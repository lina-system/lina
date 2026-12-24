-- A restart keeps the queued turn that the core opened in a chat and never began: the report of an ended goal, a question
-- that went ahead on its recommendation, and a due dated check. Nothing else opens such a turn again.
-- A turn the person stopped does not come back: the stop marked its message as carried by that turn.
-- Rollback: restore talk.recover_turns() from 0401_recover_agent_deliveries.sql; DROP FUNCTION talk.pending_opener(talk.turns);

CREATE FUNCTION talk.pending_opener(t talk.turns) RETURNS boolean
    LANGUAGE sql STABLE AS $$
    SELECT t.state = 'queued' AND t.ended_at IS NULL AND EXISTS (
        SELECT FROM talk.messages m JOIN talk.conversations c ON c.conversation_id = t.conversation_id
        WHERE m.turn_id = t.turn_id AND m.agent_id = t.agent_id AND c.kind = 'app'
            AND m.uid = 'agent:' || t.agent_id || ':' || replace(t.turn_id::text, '-', '')
            AND m.role = 'user' AND m.speaker = 'gateway' AND m.forgotten_at IS NULL
            AND m.native ?| ARRAY['ended', 'answers', 'dated_check']
            AND m.native ->> 'carried' IS DISTINCT FROM t.turn_id::text)
$$;
REVOKE ALL ON FUNCTION talk.pending_opener(talk.turns) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.pending_opener(talk.turns) TO lina_app;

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
    WHERE t.state IN ('queued', 'running') AND NOT talk.pending_routine(t) AND NOT talk.pending_opener(t)
      AND NOT (t.state = 'queued' AND EXISTS (
          SELECT FROM public.agent_deliveries AS d
          WHERE d.target_turn_id = t.turn_id AND d.target_agent = t.agent_id
            AND d.target_conversation = t.conversation_id
            AND d.state IN ('queued_next_turn', 'woke_session') AND d.read_at IS NULL)
          AND NOT EXISTS (
              SELECT FROM talk.messages AS m
              WHERE m.turn_id = t.turn_id
                AND (m.native ->> 'carried' = t.turn_id::text OR m.forgotten_at IS NOT NULL)));

    FOR v_turn_id IN
        SELECT DISTINCT turn_id FROM talk.tool_calls WHERE state = 'staged' ORDER BY turn_id
    LOOP
        PERFORM talk.settle_turn_calls(v_turn_id);
    END LOOP;
END $function$;
