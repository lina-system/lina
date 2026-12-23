-- A goal digest quotes the opening of the summaries it carries (lina#1931), and search reads stored digests. When
-- summaries are withdrawn, take their text out of every digest that quoted them, in the same transaction.
-- Rollback: DROP TRIGGER summaries_leave_digests ON memory.summaries; DROP FUNCTION memory.summaries_leave_digests(),
-- talk.withdraw_from_digests(uuid, bigint[]).

-- Runs as the owner because forgetting a shared source withdraws summaries of other agents too. One statement locks
-- every digest before the first update takes the events lock (talk.messages_emit_event).
CREATE FUNCTION talk.withdraw_from_digests(conv uuid, gone_summaries bigint[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH quoting AS (
        SELECT m.message_id,
            regexp_replace(m.content, '(^|\n)(- \[sum:(?:' || array_to_string(gone_summaries, '|') || ')\]) [^\n]*',
                '\1\2 This item was forgotten.', 'g') AS content
        FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
        WHERE t.conversation_id = conv AND m.forgotten_at IS NULL
            AND EXISTS (SELECT FROM unnest(gone_summaries) AS gone (id)
                WHERE m.native -> 'digest_summaries' @> to_jsonb(gone.id))
        ORDER BY m.message_id
        FOR NO KEY UPDATE OF m
    )
    UPDATE talk.messages AS m
    SET content = q.content, content_sha256 = encode(sha256(convert_to(q.content, 'UTF8')), 'hex')
    FROM quoting AS q
    WHERE m.message_id = q.message_id AND m.content IS DISTINCT FROM q.content;
$$;
REVOKE ALL ON FUNCTION talk.withdraw_from_digests(uuid, bigint[]) FROM PUBLIC;

CREATE FUNCTION memory.summaries_leave_digests() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    conv uuid;
    ids bigint[];
BEGIN
    FOR conv, ids IN
        SELECT conversation_id, array_agg(summary_id) FROM gone GROUP BY conversation_id ORDER BY conversation_id
    LOOP
        PERFORM talk.withdraw_from_digests(conv, ids);
    END LOOP;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.summaries_leave_digests() FROM PUBLIC;

CREATE TRIGGER summaries_leave_digests AFTER DELETE ON memory.summaries
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION memory.summaries_leave_digests();
