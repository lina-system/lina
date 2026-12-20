-- A line can cite an exact passage of a source (lina#1899). memory.spans is a range of a source's characters with
-- the digest of the text it selects; only memory.add_span writes one. A span is read back through memory.read_span,
-- which checks both digests, so a source that changed gives a mismatch and never other text. brain.line_sources may
-- carry a span, and a line has a use_state: read for a line drawn from a source no answer used, used once an answer
-- rests on it. Deleting a source deletes its spans, and with them the lines that cite them.
-- Rollback: DROP FUNCTION brain.use_line(bigint), brain.add_line(text, text, date, text, bigint[], bigint[], text);
-- recreate brain.write_line, brain.add_line and brain.add_channel_line as in 0181_line_events.sql, then DROP FUNCTION
-- brain.write_line(text, text, date, text, bigint[], bigint, bigint[], text); DELETE FROM brain.line_sources WHERE
-- span_id IS NOT NULL; ALTER TABLE brain.line_sources DROP CONSTRAINT line_sources_once, DROP COLUMN span_id, ADD
-- PRIMARY KEY (line_id, message_id); ALTER TABLE brain.lines DROP COLUMN use_state; DROP FUNCTION
-- memory.read_span(bigint), memory.add_span(bigint, integer, integer); DROP TABLE memory.spans.

-- A range of one source's characters. lina_app reads spans and writes none: add_span holds the rules.
CREATE TABLE memory.spans (
    span_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_id bigint NOT NULL REFERENCES memory.sources (source_id) ON DELETE CASCADE,
    -- The source's.
    agent_id text NOT NULL,
    -- Unicode characters of the body, counted from 0; the end is exclusive.
    start_char integer NOT NULL CHECK (start_char >= 0),
    end_char integer NOT NULL,
    -- Of the selected text's UTF-8 bytes.
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    CHECK (end_char > start_char),
    UNIQUE (source_id, start_char, end_char)
);

REVOKE ALL ON memory.spans FROM lina_app;
GRANT SELECT ON memory.spans TO lina_app;

-- The span of characters start_char .. end_char of *source*, which must be the caller's, held whole and still
-- matching its digest. The same range gives the same span. The digest is taken here, from the stored body, so no
-- caller can make a span say what the source does not.
CREATE FUNCTION memory.add_span(source bigint, start_char integer, end_char integer) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    held record;
    made bigint;
BEGIN
    SELECT s.body, s.sha256, s.agent_id INTO held
    FROM memory.sources AS s
    WHERE s.source_id = add_span.source AND s.agent_id = public.lina_current_agent();
    IF NOT FOUND THEN
        RAISE EXCEPTION 'source % is not one of the caller''s', add_span.source
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF held.body IS NULL THEN
        RAISE EXCEPTION 'source % is kept by reference, so no span of it can be checked', add_span.source
            USING ERRCODE = 'object_not_in_prerequisite_state';
    END IF;
    IF encode(sha256(convert_to(held.body, 'UTF8')), 'hex') <> held.sha256 THEN
        RAISE EXCEPTION 'source % no longer matches its digest', add_span.source
            USING ERRCODE = 'data_corrupted';
    END IF;
    IF add_span.start_char < 0 OR add_span.end_char <= add_span.start_char
       OR add_span.end_char > char_length(held.body) THEN
        RAISE EXCEPTION 'characters % to % are outside source %', add_span.start_char, add_span.end_char,
            add_span.source USING ERRCODE = 'invalid_parameter_value';
    END IF;
    INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
    VALUES (add_span.source, held.agent_id, add_span.start_char, add_span.end_char,
            encode(sha256(convert_to(substr(held.body, add_span.start_char + 1,
                                            add_span.end_char - add_span.start_char), 'UTF8')), 'hex'))
    ON CONFLICT DO NOTHING
    RETURNING span_id INTO made;
    IF made IS NULL THEN
        SELECT p.span_id INTO made FROM memory.spans AS p
        WHERE p.source_id = add_span.source AND p.start_char = add_span.start_char AND p.end_char = add_span.end_char;
    END IF;
    RETURN made;
END $$;

-- The text of *span* when the source and the selected text both still match their digests: state ok. A source whose
-- digest or selected text differs gives mismatch, and a source kept by reference gives not_held; both with a NULL
-- text, never other text. It runs with the caller's rights, so a span the caller cannot see gives no row.
CREATE FUNCTION memory.read_span(span bigint) RETURNS TABLE (state text, text text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT CASE WHEN checked.held IS NULL THEN 'not_held' WHEN checked.sound THEN 'ok' ELSE 'mismatch' END,
        CASE WHEN checked.sound THEN checked.picked END
    FROM (SELECT s.body AS held,
              s.body IS NOT NULL
                  AND encode(sha256(convert_to(s.body, 'UTF8')), 'hex') = s.sha256
                  AND char_length(s.body) >= p.end_char
                  AND encode(sha256(convert_to(substr(s.body, p.start_char + 1, p.end_char - p.start_char), 'UTF8')),
                             'hex') = p.sha256 AS sound,
              substr(s.body, p.start_char + 1, p.end_char - p.start_char) AS picked
          FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
          WHERE p.span_id = read_span.span) AS checked;
END;

REVOKE ALL ON FUNCTION memory.add_span(bigint, integer, integer), memory.read_span(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.add_span(bigint, integer, integer), memory.read_span(bigint) TO lina_app;

-- A line may cite a message and passages of it, so the key takes the span, and NULL counts as one value: a message
-- alone is still cited once. Deleting a span deletes the row, and the trigger from 0077 then deletes the line, as
-- deleting a message does.
ALTER TABLE brain.line_sources
    DROP CONSTRAINT line_sources_pkey,
    ADD COLUMN span_id bigint REFERENCES memory.spans (span_id) ON DELETE CASCADE,
    ADD CONSTRAINT line_sources_once UNIQUE NULLS NOT DISTINCT (line_id, message_id, span_id);
CREATE INDEX line_sources_span ON brain.line_sources (span_id) WHERE span_id IS NOT NULL;

-- read: drawn from a source no answer used. used: an answer rests on it. A line made before this was used.
ALTER TABLE brain.lines
    ADD COLUMN use_state text NOT NULL DEFAULT 'used' CHECK (use_state IN ('read', 'used'));

-- brain.write_line (0181) with *spans*, which must be passages of the caller's own sources, and *use_state*. Each
-- span is kept with its source's message. A line with a span is external: an outside source is the least trusted. A
-- repeated text keeps each new span on the line that holds it, as it keeps each new message. *use_state* used raises
-- a read line to used, and nothing lowers one.
CREATE FUNCTION brain.write_line(page text, who text, at date, text text, sources bigint[], channel_source bigint,
                                 spans bigint[], use_state text) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    page_owner text := '*';
    made bigint;
    held bigint;
BEGIN
    IF write_line.use_state IS NULL OR write_line.use_state NOT IN ('read', 'used') THEN
        RAISE EXCEPTION 'use_state % is neither read nor used', write_line.use_state
            USING ERRCODE = 'check_violation';
    END IF;
    IF write_line.page IS NOT NULL THEN
        SELECT p.agent_id INTO page_owner FROM brain.pages AS p WHERE p.slug = write_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()), false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', write_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(write_line.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(write_line.spans) AS c(span_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS p
                                 WHERE p.span_id = c.span_id AND p.agent_id = public.lina_current_agent())) THEN
        RAISE EXCEPTION 'a span of the line is not a passage of a source of the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT l.line_id INTO held
    FROM brain.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND memory.fold(l.text) = memory.fold(write_line.text)
    ORDER BY l.line_id
    LIMIT 1;
    IF held IS NULL THEN
        INSERT INTO brain.lines (agent_id, page_slug, who, at, grade, text, use_state)
        VALUES (page_owner, write_line.page, write_line.who, write_line.at,
                CASE WHEN write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0 THEN 'external'
                     ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                           FROM memory.messages AS m WHERE m.message_id = ANY (write_line.sources))
                END,
                write_line.text, write_line.use_state)
        RETURNING line_id INTO made;
        IF write_line.channel_source IS NOT NULL THEN
            INSERT INTO brain.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
        END IF;
    END IF;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen)
    SELECT DISTINCT coalesce(made, held), s.message_id, page_owner, write_line.at
    FROM unnest(write_line.sources) AS s(message_id)
    ON CONFLICT DO NOTHING;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen, span_id)
    SELECT DISTINCT coalesce(made, held), s.message_id, page_owner, write_line.at, p.span_id
    FROM unnest(write_line.spans) AS c(span_id)
    JOIN memory.spans AS p ON p.span_id = c.span_id
    JOIN memory.sources AS s ON s.source_id = p.source_id
    ON CONFLICT DO NOTHING;
    IF held IS NOT NULL AND write_line.use_state = 'used' THEN
        UPDATE brain.lines AS l SET use_state = 'used' WHERE l.line_id = held AND l.use_state = 'read';
    END IF;
    INSERT INTO brain.line_events (line_id, kind, sources, channel_source, after)
    VALUES (coalesce(made, held), CASE WHEN made IS NULL THEN 'repeated' ELSE 'added' END, write_line.sources,
            write_line.channel_source, left(write_line.text, 300));
    RETURN made;
END $$;

REVOKE ALL ON FUNCTION brain.write_line(text, text, date, text, bigint[], bigint, bigint[], text) FROM PUBLIC;

-- The two callers move to it before the body of 0181 goes: both are SQL functions that hold it by reference.
CREATE OR REPLACE FUNCTION brain.add_channel_line(page text, who text, at date, text text, source bigint)
    RETURNS bigint
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT brain.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                            '{}', add_channel_line.source, '{}', 'used');
END;

DROP FUNCTION brain.add_line(text, text, date, text, bigint[]);

-- One line on *page* or about *who*, drawn from *sources* and from *spans*: brain.write_line with no channel source.
-- A call with five arguments is as before.
CREATE FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[],
                               spans bigint[] DEFAULT '{}', use_state text DEFAULT 'used') RETURNS bigint
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT brain.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                            add_line.spans, add_line.use_state);
END;

DROP FUNCTION brain.write_line(text, text, date, text, bigint[], bigint);

-- Marks *line*, shared or the caller's, as used: an answer rests on it now. A used line stays used.
CREATE FUNCTION brain.use_line(line bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE brain.lines SET use_state = 'used'
    WHERE line_id = use_line.line AND agent_id IN ('*', public.lina_current_agent());
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is neither shared nor the caller''s', use_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $$;

REVOKE ALL ON FUNCTION brain.add_line(text, text, date, text, bigint[], bigint[], text), brain.use_line(bigint)
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.add_line(text, text, date, text, bigint[], bigint[], text), brain.use_line(bigint)
    TO lina_app;
