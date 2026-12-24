-- Reading an old message again must not bring back a line that was replaced, ended or forgotten since. Only a message
-- sent after the correction or the forget states the fact anew, whichever messages the closed line cited.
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
    closed timestamptz;
BEGIN
    IF cardinality(add_line.sources) > 0 AND public.lina_current_person() IS NOT NULL THEN
        PERFORM memory.check_sources(add_line.sources);
        -- A correction dates from the message that made it: this message may be read long after a later one was sent.
        SELECT max(coalesce(
            (SELECT max(coalesce(m.ts, m.observed_at)) FROM talk.messages AS m WHERE m.message_id = ANY(e.sources)),
            e.at)) INTO closed
        FROM memory.lines AS l
        JOIN memory.line_events AS e ON e.line_id = l.line_id AND e.kind = l.state
        WHERE l.state IN ('replaced', 'ended')
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = public.lina_current_person()
            AND (l.page_slug = add_line.page
                 OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
            AND memory.fold(l.text) = folded;
        SELECT greatest(closed, max(f.forgotten_at)) INTO closed
        FROM memory.forgotten AS f
        WHERE f.kind = 'line' AND f.source_message_id = ANY(add_line.sources)
            AND f.content_sha256 = encode(sha256(convert_to(folded, 'UTF8')), 'hex');
        IF closed IS NOT NULL THEN
            SELECT coalesce(array_agg(c.message_id ORDER BY c.n), '{}') INTO stated
            FROM unnest(add_line.sources) WITH ORDINALITY AS c(message_id, n)
            JOIN talk.messages AS m ON m.message_id = c.message_id
            WHERE coalesce(m.ts, m.observed_at) > closed;
            IF cardinality(stated) = 0 AND coalesce(cardinality(add_line.spans), 0) = 0 THEN
                RETURN NULL;
            END IF;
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
