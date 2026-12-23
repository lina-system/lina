-- A goal digest quotes the opening of the summaries it carries (lina#1931), and search reads stored digests. When a
-- summary is withdrawn, take its text out of every digest that quoted it, in the same transaction.
-- Rollback: DROP TRIGGER summaries_leave_digests ON memory.summaries; DROP FUNCTION memory.summaries_leave_digests(),
-- talk.withdraw_from_digests(uuid, bigint).

-- Runs as the owner because forgetting a shared source withdraws summaries of other agents too.
CREATE FUNCTION talk.withdraw_from_digests(conv uuid, gone_summary bigint) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH quoting AS (
        SELECT m.message_id,
            regexp_replace(m.content, '(^|\n)(- \[sum:' || gone_summary || '\]) [^\n]*',
                '\1\2 This item was forgotten.', 'g') AS content
        FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
        WHERE t.conversation_id = conv AND m.native -> 'digest_summaries' @> to_jsonb(gone_summary)
            AND m.forgotten_at IS NULL
        ORDER BY m.message_id
        FOR UPDATE OF m
    )
    UPDATE talk.messages AS m
    SET content = q.content, content_sha256 = encode(sha256(convert_to(q.content, 'UTF8')), 'hex')
    FROM quoting AS q
    WHERE m.message_id = q.message_id AND m.content IS DISTINCT FROM q.content;
$$;
REVOKE ALL ON FUNCTION talk.withdraw_from_digests(uuid, bigint) FROM PUBLIC;

CREATE FUNCTION memory.summaries_leave_digests() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM talk.withdraw_from_digests(OLD.conversation_id, OLD.summary_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.summaries_leave_digests() FROM PUBLIC;

CREATE TRIGGER summaries_leave_digests AFTER DELETE ON memory.summaries
    FOR EACH ROW EXECUTE FUNCTION memory.summaries_leave_digests();
