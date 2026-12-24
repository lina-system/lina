-- Reading an old message again must not bring back a line that was replaced, ended or forgotten since. A fact that cites
-- an old message is refused, also when it cites a later one beside it: the later one may say nothing about it.
-- Rollback: restore memory.add_line from 0292_contested_facts.sql, then drop talk.message_times.

-- When each of these messages was sent. The memory domain asks here instead of reading talk's table.
CREATE FUNCTION talk.message_times(ids bigint[]) RETURNS TABLE (message_id bigint, sent_at timestamptz)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.message_id, coalesce(m.ts, m.observed_at) FROM talk.messages AS m WHERE m.message_id = ANY(ids)
$$;
REVOKE ALL ON FUNCTION talk.message_times(bigint[]) FROM PUBLIC;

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
BEGIN
    IF cardinality(add_line.sources) > 0 AND public.lina_current_person() IS NOT NULL THEN
        PERFORM memory.check_sources(add_line.sources);
        IF EXISTS (
            SELECT 1 FROM memory.forgotten AS f
            WHERE f.kind = 'line' AND f.source_message_id = ANY(add_line.sources)
                AND f.content_sha256 = encode(sha256(convert_to(folded, 'UTF8')), 'hex')) THEN
            RETURN NULL;
        END IF;
        -- An old message is one the closed line cites, or one sent no later than the message that corrected it. A
        -- message that took part in the correction itself can also say that the fact holds again.
        IF EXISTS (
            SELECT 1 FROM memory.lines AS l
            JOIN memory.line_events AS e ON e.line_id = l.line_id AND e.kind = l.state
            CROSS JOIN talk.message_times(add_line.sources) AS m
            WHERE l.state IN ('replaced', 'ended')
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.holder = public.lina_current_person()
                AND (l.page_slug = add_line.page
                     OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
                AND memory.fold(l.text) = folded
                AND (EXISTS (SELECT 1 FROM memory.line_sources AS s
                             WHERE s.line_id = l.line_id AND s.message_id = m.message_id)
                     OR (m.message_id <> ALL(e.sources)
                         AND m.sent_at <= (SELECT min(k.sent_at) FROM talk.message_times(e.sources) AS k)))) THEN
            RETURN NULL;
        END IF;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                           add_line.spans, add_line.use_state, NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                               add_line.spans, add_line.use_state, NULL, written.line_id, add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;
