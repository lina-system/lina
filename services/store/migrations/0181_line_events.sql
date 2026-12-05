-- The history of the brain's lines (lina#1897). Each change to a line, and each rewrite of a page's compiled truth,
-- leaves one row in brain.line_events: the kind, the messages that caused it, the time, and a summary of at most 300
-- characters of the text before and after. Bodies of earlier versions are not stored. A row names its line, or, for
-- compiled truth, its page, and goes with it (cascade): no summary of a line's text outlives the line, so forgetting
-- a message still deletes everything drawn from it. The message ids stay plain ids with no foreign key: each is a
-- source of the line, a line goes when any source goes, and its events go with it. Only the owner's rights write the
-- table; lina_app has no grant on it and reaches it through the functions below. The kinds refused, ended,
-- contested, forgotten, and replaced for a line are written by later changes; this one only allows them. confirmed
-- is not a kind of the issue's list, but a confirmation changes a line, so brain.confirm_line and
-- brain.confirm_repeated write it.
-- Rollback: DROP TABLE brain.line_events; recreate brain.add_line as in 0176_repeated_line.sql,
-- brain.add_channel_line as in 0172_channel_roster.sql, brain.confirm_repeated as in 0176_repeated_line.sql,
-- brain.confirm_line and brain.set_compiled as in 0173_nightly_batch.sql; then DROP FUNCTION
-- brain.write_line(text, text, date, text, bigint[], bigint).

CREATE TABLE brain.line_events (
    event_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- A line's event, or (line_id NULL) a page's compiled-truth event.
    line_id bigint REFERENCES brain.lines (line_id) ON DELETE CASCADE,
    page_slug text REFERENCES brain.pages (slug) ON UPDATE CASCADE ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN
        ('added', 'repeated', 'confirmed', 'replaced', 'ended', 'contested', 'refused', 'forgotten')),
    -- A code, only for refused and ended.
    reason text,
    -- The memory.messages ids that caused it.
    sources bigint[] NOT NULL DEFAULT '{}',
    -- The channel.messages id that caused it.
    channel_source bigint,
    at timestamptz NOT NULL DEFAULT now(),
    -- The first 300 characters of the text the event replaced, and of the text it brought.
    before text CHECK (char_length(before) <= 300),
    after text CHECK (char_length(after) <= 300),
    CHECK (num_nonnulls(line_id, page_slug) = 1),
    CHECK ((reason IS NOT NULL) = (kind IN ('refused', 'ended')))
);
CREATE INDEX line_events_line ON brain.line_events (line_id) WHERE line_id IS NOT NULL;
CREATE INDEX line_events_page ON brain.line_events (page_slug) WHERE page_slug IS NOT NULL;

-- One line on *page* (shared or the caller's), or about *who* when no page claims it yet, drawn from message
-- *sources*, which must be messages the caller may read, or from channel message *channel_source*. It is trusted no
-- more than its least trusted source and never above agent: a conclusion is an agent's inference even from the
-- owner's own words. A channel message is external, so its line is too, with its row of brain.line_channel_sources. A
-- text the page already holds, once folded, is not stored again: each new message source is kept on that line with
-- *at* as the date it was seen, a channel source is not kept, and the line id is NULL. A new line writes added, a
-- repeat writes repeated on the line that holds the text. Only brain.add_line and brain.add_channel_line call it.
CREATE FUNCTION brain.write_line(page text, who text, at date, text text, sources bigint[], channel_source bigint)
    RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    page_owner text := '*';
    made bigint;
    held bigint;
BEGIN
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
    SELECT l.line_id INTO held
    FROM brain.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND memory.fold(l.text) = memory.fold(write_line.text)
    ORDER BY l.line_id
    LIMIT 1;
    IF held IS NOT NULL THEN
        INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen)
        SELECT DISTINCT held, s.message_id, page_owner, write_line.at
        FROM unnest(write_line.sources) AS s(message_id)
        ON CONFLICT DO NOTHING;
        INSERT INTO brain.line_events (line_id, kind, sources, channel_source, after)
        VALUES (held, 'repeated', write_line.sources, write_line.channel_source, left(write_line.text, 300));
        RETURN NULL;
    END IF;
    INSERT INTO brain.lines (agent_id, page_slug, who, at, grade, text)
    VALUES (page_owner, write_line.page, write_line.who, write_line.at,
            CASE WHEN write_line.channel_source IS NOT NULL THEN 'external'
                 ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                       FROM memory.messages AS m WHERE m.message_id = ANY (write_line.sources))
            END,
            write_line.text)
    RETURNING line_id INTO made;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen)
    SELECT DISTINCT made, s.message_id, page_owner, write_line.at
    FROM unnest(write_line.sources) AS s(message_id);
    IF write_line.channel_source IS NOT NULL THEN
        INSERT INTO brain.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
    END IF;
    INSERT INTO brain.line_events (line_id, kind, sources, channel_source, after)
    VALUES (made, 'added', write_line.sources, write_line.channel_source, left(write_line.text, 300));
    RETURN made;
END $$;

REVOKE ALL ON FUNCTION brain.write_line(text, text, date, text, bigint[], bigint) FROM PUBLIC;

-- One line on *page* or about *who*, drawn from *sources*: brain.write_line with no channel source.
CREATE OR REPLACE FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT brain.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL);
END;

-- One line drawn from channel message *source*, under add_line's page and repeated-text rules. Every channel message
-- is external, so the line is too.
CREATE OR REPLACE FUNCTION brain.add_channel_line(page text, who text, at date, text text, source bigint)
    RETURNS bigint
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT brain.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                            '{}', add_channel_line.source);
END;

-- Sets confirmed_by on each external line the caller reads whose live external message sources span two rooms. The
-- confirming message is the latest source from a room other than the earliest source's room, unless its text equals
-- another source's or repeats 40 characters of it, as the promote refiner judges a copy. Each line it confirms writes
-- confirmed with that message. One room, a copy, or a second call writes nothing.
CREATE OR REPLACE FUNCTION brain.confirm_repeated() RETURNS void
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
            IF FOUND THEN
                INSERT INTO brain.line_events (line_id, kind, sources)
                VALUES (candidate.line_id, 'confirmed', ARRAY[candidate.message_id]);
            END IF;
            taken := candidate.line_id;
        END IF;
    END LOOP;
END $$;

-- Sets confirmed_by on an external *line* the caller reads, and writes confirmed with *by*. *by* is the person's
-- message to the calling agent, or an external message from another room than every source of the line; any other
-- message is refused.
CREATE OR REPLACE FUNCTION brain.confirm_line(line bigint, by bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM brain.lines AS l
                   WHERE l.line_id = confirm_line.line AND l.grade = 'external'
                       AND l.agent_id IN ('*', public.lina_current_agent())) THEN
        RAISE EXCEPTION 'line % is not an external line the caller reads', confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT EXISTS (SELECT 1 FROM memory.messages AS m
                   WHERE m.message_id = confirm_line.by AND m.forgotten_at IS NULL
                       AND ((m.agent_id = public.lina_current_agent() AND m.speaker = 'owner' AND m.grade = 'owner')
                            OR (m.source = 'messages' AND m.grade = 'external'
                                AND NOT EXISTS (SELECT 1 FROM brain.line_sources AS s
                                                JOIN memory.messages AS source USING (message_id)
                                                WHERE s.line_id = confirm_line.line
                                                    AND source.conversation_id IS NOT DISTINCT FROM m.conversation_id)))) THEN
        RAISE EXCEPTION 'message % does not confirm line %', confirm_line.by, confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE brain.lines SET confirmed_by = confirm_line.by WHERE line_id = confirm_line.line;
    INSERT INTO brain.line_events (line_id, kind, sources)
    VALUES (confirm_line.line, 'confirmed', ARRAY[confirm_line.by]);
END $$;

-- Writes the compiled truth of *page*, a shared page or the caller's own. A text that differs from the one it
-- replaces writes replaced, with a summary of both; the same text writes nothing.
CREATE OR REPLACE FUNCTION brain.set_compiled(page text, text text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    old text;
BEGIN
    SELECT p.compiled_truth INTO old
    FROM brain.pages AS p
    WHERE p.slug = set_compiled.page AND p.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'page % is neither shared nor the caller''s', set_compiled.page
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE brain.pages SET compiled_truth = set_compiled.text, compiled_at = now()
    WHERE slug = set_compiled.page;
    IF old IS DISTINCT FROM set_compiled.text THEN
        INSERT INTO brain.line_events (page_slug, kind, before, after)
        VALUES (set_compiled.page, 'replaced', left(old, 300), left(set_compiled.text, 300));
    END IF;
END $$;
