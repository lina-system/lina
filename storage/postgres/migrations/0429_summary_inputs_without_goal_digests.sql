-- Leave a goal wake's own digest out of the inputs of a conversation summary (lina#1931): the digest restates rows the
-- goal already holds, and a wake may carry these summaries. core/src/talk/records.rs leaves out the same rows.
-- Summaries made before this keep the inputs they were built from.
-- Rollback: restore talk.summary_inputs(uuid, bigint, bigint) from 0336_summary_tree.sql.
CREATE OR REPLACE FUNCTION talk.summary_inputs(conv uuid, first_seq bigint, last_seq bigint)
    RETURNS TABLE (turn_id uuid, seq bigint, message_id bigint, revision text, grade text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT t.turn_id, t.seq, m.message_id, m.message_id::text || ':' || m.xmin::text, m.grade
    FROM talk.turns t JOIN talk.messages m USING (turn_id)
    WHERE t.conversation_id = conv AND t.seq BETWEEN first_seq AND last_seq AND m.forgotten_at IS NULL
        AND (m.native ? 'digest') IS NOT TRUE;
$$;
