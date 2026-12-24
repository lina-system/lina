-- A restart keeps queued turns that never began and that nothing else would open again:
-- 1. The turn of an agent delivery nobody has read yet. talk.recover_turns() interrupted it before the core reloaded unread
--    deliveries, so the message was never delivered while its receipt said it was queued.
-- 2. A turn the core opened in a chat: the report of an ended goal, a question that went ahead on its recommendation, and a
--    due dated check.
-- A turn the person stopped before it began does not come back: the stop marked its message as carried by that turn.
-- A turn whose message was forgotten does not come back either: forgetting clears that mark and the words.
-- Rollback: restore talk.recover_turns() from 0356_talk_call_dispatch.sql; DROP FUNCTION talk.pending_opener(talk.turns);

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
