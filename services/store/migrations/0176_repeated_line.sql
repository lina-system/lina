-- A repeated line keeps its later message source (lina#1852). brain.add_line used to return NULL and drop the
-- source when the page already held the text. It still stores no second copy: the existing line keeps its text and
-- its date, and each new message source is kept with the date the call was given. brain.confirm_repeated then
-- confirms an external line whose sources come from two rooms. One room does not. The index still inserts a source
-- with no date, so that source is seen on the day it is indexed.
-- Rollback: DROP FUNCTION brain.confirm_repeated(); ALTER TABLE brain.line_sources DROP COLUMN seen; recreate
-- brain.add_line as in 0077_brain_lines.sql.

ALTER TABLE brain.line_sources ADD COLUMN seen date;

UPDATE brain.line_sources AS s SET seen = l.at FROM brain.lines AS l WHERE l.line_id = s.line_id;

ALTER TABLE brain.line_sources
    ALTER COLUMN seen SET NOT NULL,
    ALTER COLUMN seen SET DEFAULT current_date;

-- One line on *page* (shared or the caller's), or about *who* when no page claims it yet, drawn from *sources*, which
-- must be messages the caller may read. It is trusted no more than its least trusted source and never above agent: a
-- conclusion is an agent's inference even from the owner's own words. A text the page already holds, once folded, is
-- not stored again: each new message source is kept on that line with *at* as the date it was seen, and the line id
-- is NULL.
CREATE OR REPLACE FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    page_owner text := '*';
    made bigint;
BEGIN
    IF add_line.page IS NOT NULL THEN
        SELECT p.agent_id INTO page_owner FROM brain.pages AS p WHERE p.slug = add_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()), false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', add_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(add_line.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT l.line_id INTO made
    FROM brain.lines AS l
    WHERE (l.page_slug = add_line.page
           OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
        AND memory.fold(l.text) = memory.fold(add_line.text)
    ORDER BY l.line_id
    LIMIT 1;
    IF made IS NOT NULL THEN
        INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen)
        SELECT DISTINCT made, s.message_id, page_owner, add_line.at
        FROM unnest(add_line.sources) AS s(message_id)
        ON CONFLICT DO NOTHING;
        RETURN NULL;
    END IF;
    INSERT INTO brain.lines (agent_id, page_slug, who, at, grade, text)
    VALUES (page_owner, add_line.page, add_line.who, add_line.at,
            (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
             FROM memory.messages AS m WHERE m.message_id = ANY (add_line.sources)),
            add_line.text)
    RETURNING line_id INTO made;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen)
    SELECT DISTINCT made, s.message_id, page_owner, add_line.at
    FROM unnest(add_line.sources) AS s(message_id);
    RETURN made;
END $$;

-- Sets confirmed_by on each external line the caller reads whose live external message sources span two rooms. The
-- confirming message is the latest source from a room other than the earliest source's room, unless its text equals
-- another source's or repeats 40 characters of it, as the promote refiner judges a copy. One room, a copy, or a
-- second call writes nothing.
CREATE FUNCTION brain.confirm_repeated() RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    candidate record;
    said text;
    raw text;
    other text;
    copied boolean;
    taken bigint := NULL;
    i integer;
BEGIN
    FOR candidate IN
        SELECT src.line_id, src.message_id, src.content
        FROM (
            SELECT s.line_id, m.message_id, m.content, m.conversation_id, s.seen,
                first_value(m.conversation_id) OVER (
                    PARTITION BY s.line_id ORDER BY s.seen, m.message_id
                ) AS first_room
            FROM brain.line_sources AS s
            JOIN brain.lines AS l ON l.line_id = s.line_id
            JOIN memory.messages AS m ON m.message_id = s.message_id
            WHERE l.grade = 'external'
                AND l.confirmed_by IS NULL
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND m.forgotten_at IS NULL
                AND m.source = 'messages'
                AND m.grade = 'external'
        ) AS src
        WHERE src.conversation_id IS DISTINCT FROM src.first_room
        ORDER BY src.line_id, src.seen DESC, src.message_id DESC
    LOOP
        IF taken IS NOT DISTINCT FROM candidate.line_id THEN
            CONTINUE;
        END IF;
        said := btrim(regexp_replace(lower(normalize(coalesce(candidate.content, ''), NFKC)),
                                      '[[:space:]]+', ' ', 'g'));
        copied := false;
        FOR other IN
            SELECT m.content
            FROM brain.line_sources AS s
            JOIN memory.messages AS m ON m.message_id = s.message_id
            WHERE s.line_id = candidate.line_id
                AND s.message_id <> candidate.message_id
                AND m.forgotten_at IS NULL
                AND m.source = 'messages'
                AND m.grade = 'external'
        LOOP
            raw := btrim(regexp_replace(lower(normalize(coalesce(other, ''), NFKC)),
                                         '[[:space:]]+', ' ', 'g'));
            IF said = raw THEN
                copied := true;
            ELSIF char_length(said) >= 40 THEN
                FOR i IN 1 .. char_length(said) - 39 LOOP
                    IF strpos(raw, substr(said, i, 40)) > 0 THEN
                        copied := true;
                        EXIT;
                    END IF;
                END LOOP;
            END IF;
            EXIT WHEN copied;
        END LOOP;
        IF NOT copied THEN
            UPDATE brain.lines SET confirmed_by = candidate.message_id
            WHERE line_id = candidate.line_id AND confirmed_by IS NULL;
            taken := candidate.line_id;
        END IF;
    END LOOP;
END $$;

REVOKE ALL ON FUNCTION brain.confirm_repeated() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.confirm_repeated() TO lina_app;
