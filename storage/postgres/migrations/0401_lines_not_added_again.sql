-- Reading an old message again must not bring back a line that was replaced, ended or forgotten since.
-- Rollback: restore memory.add_line from 0292_contested_facts.sql.

CREATE OR REPLACE FUNCTION memory.add_line(
    page text,
    who text,
    at date,
    text text,
    sources bigint[],
    spans bigint[] DEFAULT '{}'::bigint[],
    use_state text DEFAULT 'used'::text,
    subject_key text DEFAULT NULL
)
 RETURNS bigint
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    written record;
    folded text := memory.fold(add_line.text);
    stated bigint[] := add_line.sources;
BEGIN
    IF cardinality(add_line.sources) > 0 AND public.lina_current_person() IS NOT NULL THEN
        PERFORM memory.check_sources(add_line.sources);
        -- The ledger names each message a forgotten line came from. Another message may still state the fact.
        SELECT coalesce(array_agg(c.message_id ORDER BY c.n), '{}') INTO stated
        FROM unnest(add_line.sources) WITH ORDINALITY AS c(message_id, n)
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS f
            WHERE f.kind = 'line' AND f.source_message_id = c.message_id
                AND f.content_sha256 = encode(sha256(convert_to(folded, 'UTF8')), 'hex'));
        -- A line that was replaced or ended after these messages is not news from them. A message it did not cite is.
        IF coalesce(cardinality(add_line.spans), 0) = 0 AND NOT EXISTS (
            SELECT 1 FROM unnest(stated) AS c(message_id)
            WHERE NOT EXISTS (
                SELECT 1 FROM memory.lines AS l
                JOIN memory.line_sources AS s ON s.line_id = l.line_id
                WHERE s.message_id = c.message_id
                    AND l.state IN ('replaced', 'ended')
                    AND l.at >= add_line.at
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.holder = public.lina_current_person()
                    AND (l.page_slug = add_line.page
                         OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
                    AND memory.fold(l.text) = folded)) THEN
            RETURN NULL;
        END IF;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, stated, NULL,
                           add_line.spans, add_line.use_state, NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, stated, NULL,
                               add_line.spans, add_line.use_state, NULL, written.line_id, add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;
