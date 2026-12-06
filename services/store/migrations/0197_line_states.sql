-- The states of a line (lina#1738). A line is current, replaced (by another line, kept as its successor), ended (with
-- a time and a reason code) or contested (with one other line of its place, each pointing at the other). A fact can
-- change without losing what was known before: nothing is deleted by a change of state, and each change writes its
-- row of brain.line_events. Cards, search and consolidation show only current and contested lines. A line graded owner
-- or a line of a page file is the person's own: it is replaced or ended only by the person's own message, and any
-- other attempt changes nothing and writes refused. That refusal is an outcome, not an error, so its event stays.
-- An event of these kinds holds the text of its own line only: the text of a successor, of a contested partner or of
-- a refused call belongs to another line or message, and would outlive it when that one is deleted.
-- A text close to a shown line of its place (0.8 of its terms) is not written beside it unasked: brain.write_line
-- answers similar, and the caller says whether the new text replaces that line or keeps both.
-- Rollback: recreate memory.search as in 0157_vector_leg.sql, brain.write_line(text, text, date, text, bigint[],
-- bigint, bigint[], text), brain.add_line and brain.add_channel_line as in 0195_spans.sql; then DROP FUNCTION
-- brain.remember_line(text, date, text, bigint, bigint, bigint), brain.end_line(bigint, text, bigint[]),
-- brain.contest_lines(bigint, bigint, bigint[]), brain.write_line(text, text, date, text, bigint[], bigint, bigint[],
-- text, bigint, bigint), brain.similar_line(text, text, text, bigint), brain.person_said(bigint[]),
-- brain.check_sources(bigint[]), brain.stale_compiled(text);
-- DROP TRIGGER lines_partner_gone ON brain.lines; DROP FUNCTION brain.partner_gone(); ALTER TABLE brain.lines DROP
-- COLUMN contested_with, DROP COLUMN end_reason, DROP COLUMN ended_at, DROP COLUMN replaced_by, DROP COLUMN state.

-- Every existing line becomes current.
ALTER TABLE brain.lines
    ADD COLUMN state text NOT NULL DEFAULT 'current'
        CHECK (state IN ('current', 'replaced', 'ended', 'contested')),
    -- A replaced line whose successor was deleted (its source was forgotten) stays replaced with no successor.
    ADD COLUMN replaced_by bigint REFERENCES brain.lines (line_id) ON DELETE SET NULL,
    ADD COLUMN ended_at timestamptz,
    ADD COLUMN end_reason text CHECK (end_reason ~ '^[a-z][a-z_]*$'),
    -- SET NULL, not a BEFORE DELETE trigger on the partner: a statement that deletes both lines of a pair (their page
    -- going) would see the trigger modify a row the statement still has to delete, and fail.
    ADD COLUMN contested_with bigint REFERENCES brain.lines (line_id) ON DELETE SET NULL,
    ADD CHECK (replaced_by IS NULL OR state = 'replaced'),
    ADD CHECK (replaced_by <> line_id),
    ADD CHECK ((state = 'ended') = (ended_at IS NOT NULL) AND (state = 'ended') = (end_reason IS NOT NULL)),
    ADD CHECK ((state = 'contested') = (contested_with IS NOT NULL)),
    ADD CHECK (contested_with <> line_id);

-- A contested line whose partner was deleted goes back to current, so "contested with nothing" never exists.
CREATE FUNCTION brain.partner_gone() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.state := 'current';
    RETURN NEW;
END $$;

CREATE TRIGGER lines_partner_gone BEFORE UPDATE OF contested_with ON brain.lines
    FOR EACH ROW WHEN (NEW.state = 'contested' AND NEW.contested_with IS NULL)
    EXECUTE FUNCTION brain.partner_gone();

-- Raises unless every one of *sources* is a message the caller may read: its own, or one shared with all agents.
CREATE FUNCTION brain.check_sources(sources bigint[]) RETURNS void
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM unnest(check_sources.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $$;

-- The person said so: there are *sources*, and each is the person's own message to the calling agent, not forgotten,
-- as brain.confirm_line takes the person's message.
CREATE FUNCTION brain.person_said(sources bigint[]) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(cardinality(person_said.sources), 0) > 0
        AND NOT EXISTS (SELECT 1 FROM unnest(person_said.sources) AS s(message_id)
                        WHERE NOT EXISTS (SELECT 1 FROM memory.messages AS m
                                          WHERE m.message_id = s.message_id
                                              AND m.agent_id = public.lina_current_agent()
                                              AND m.speaker = 'owner' AND m.grade = 'owner'
                                              AND m.forgotten_at IS NULL));
END;

-- The shown line of *page* (or about *who* when *page* is NULL), other than *other*, that holds the largest share of
-- the terms of *text*, when that share is at least 0.8; the newest on a tie. The terms are the distinct non-empty
-- memory.term of the words of *text*; a line holds a term its folded text contains.
CREATE FUNCTION brain.similar_line(page text, who text, text text, other bigint) RETURNS bigint
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH terms AS (
        SELECT DISTINCT memory.term(word) AS term
        FROM regexp_split_to_table(similar_line.text, '[[:space:]]+') AS word
        WHERE memory.term(word) <> ''
    )
    SELECT l.line_id
    FROM brain.lines AS l,
        LATERAL (SELECT count(*) FILTER (WHERE strpos(memory.fold(l.text), terms.term) > 0)::numeric
                     / nullif(count(*), 0) AS share
                 FROM terms) AS held
    WHERE (l.page_slug = similar_line.page
           OR (similar_line.page IS NULL AND l.page_slug IS NULL AND l.who = similar_line.who))
        AND l.state IN ('current', 'contested')
        AND l.line_id IS DISTINCT FROM similar_line.other
        AND held.share >= 0.8
    ORDER BY held.share DESC, l.at DESC, l.line_id DESC
    LIMIT 1;
END;

-- Empties the compiled truth of *page*, a page of rows, when a line of it was replaced or ended: the text may still
-- say what that line said, and a card and a search would show it until the next consolidation writes it again. A
-- file's compiled truth is the file's own and stays. The consolidate refiner's mark for the page goes too: the lines
-- that stand may be the very ones it last read, and with the mark it would never write the text again.
CREATE FUNCTION brain.stale_compiled(page text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    old text;
BEGIN
    SELECT p.compiled_truth INTO old
    FROM brain.pages AS p
    WHERE p.slug = stale_compiled.page AND p.path IS NULL AND p.compiled_truth <> ''
    FOR UPDATE;
    IF FOUND THEN
        UPDATE brain.pages SET compiled_truth = '', compiled_at = now() WHERE slug = stale_compiled.page;
        INSERT INTO brain.line_events (page_slug, kind, before, after)
        VALUES (stale_compiled.page, 'replaced', left(old, 300), '');
        DELETE FROM memory.refine_marks WHERE refiner = 'consolidate' AND subject = stale_compiled.page;
    END IF;
END $$;

-- One line on *page* (shared or the caller's), or about *who* when no page claims it yet, drawn from message
-- *sources*, which must be messages the caller may read, or from channel message *channel_source*. It is trusted no
-- more than its least trusted source and never above agent; a channel message is external, so its line is too.
-- *spans* and *use_state* are as 0195 has them: the passages of the caller's own sources the line cites, which make it
-- external, and read or used, where used raises a read line that holds the text and nothing lowers one.
-- *replaces* and *keeps*, when given, name a line of the same place the caller reads, else the outcome is missing;
-- *replaces* may also name a line of a file marked as a person's when *page* is that person's shared page.
-- In order:
-- - a *replaces* line that is not shown: closed, with its successor when it has one;
-- - a protected *replaces* line (graded owner, or of a file) that the person did not say to change: refused, written
--   as its event and nothing else;
-- - a shown line of the place with the same folded text keeps each new message source and span with *at* as the date
--   it was seen, and writes repeated: outcome repeated with that line;
-- - unless *keeps* is given, a similar line (brain.similar_line): outcome similar, nothing written. Two alike texts
--   from one message can be two facts (a daughter and a son who start school in March), so only the caller decides;
-- - otherwise the new line, its sources and added: outcome added.
-- A repeated or added line replaces the *replaces* line, whose contested partner goes back to current.
CREATE FUNCTION brain.write_line(page text, who text, at date, text text, sources bigint[], channel_source bigint,
                                 spans bigint[], use_state text, replaces bigint, keeps bigint)
    RETURNS TABLE (outcome text, line_id bigint)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    page_owner text := '*';
    prior brain.lines;
    alike bigint;
    held bigint;
    made bigint;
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
    PERFORM brain.check_sources(write_line.sources);
    IF EXISTS (SELECT 1 FROM unnest(write_line.spans) AS c(span_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS p
                                 WHERE p.span_id = c.span_id AND p.agent_id = public.lina_current_agent())) THEN
        RAISE EXCEPTION 'a span of the line is not a passage of a source of the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF write_line.replaces IS NOT NULL THEN
        SELECT l.* INTO prior
        FROM brain.lines AS l
        WHERE l.line_id = write_line.replaces AND l.agent_id IN ('*', public.lina_current_agent())
            AND (l.page_slug = write_line.page
                 OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who)
                 -- A card shows the lines of a person's marked files beside those of the person's shared page, and
                 -- a file takes no line from here: the line that corrects one goes on the shared page.
                 OR EXISTS (SELECT 1 FROM brain.pages AS file, brain.pages AS shared
                            WHERE file.slug = l.page_slug AND file.path IS NOT NULL
                                AND shared.slug = write_line.page AND shared.agent_id = '*'
                                AND shared.person = file.marked_person))
        FOR UPDATE OF l;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'missing', write_line.replaces;
            RETURN;
        END IF;
    END IF;
    IF write_line.keeps IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM brain.lines AS l
                        WHERE l.line_id = write_line.keeps AND l.agent_id IN ('*', public.lina_current_agent())
                            AND (l.page_slug = write_line.page
                                 OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))) THEN
        RETURN QUERY SELECT 'missing', write_line.keeps;
        RETURN;
    END IF;
    IF write_line.replaces IS NOT NULL THEN
        IF prior.state NOT IN ('current', 'contested') THEN
            RETURN QUERY SELECT 'closed', coalesce(prior.replaced_by, prior.line_id);
            RETURN;
        END IF;
        IF (prior.grade = 'owner' OR prior.in_file) AND NOT brain.person_said(write_line.sources) THEN
            INSERT INTO brain.line_events (line_id, kind, reason, sources, channel_source, before)
            VALUES (prior.line_id, 'refused', 'owner_line', write_line.sources, write_line.channel_source,
                    left(prior.text, 300));
            RETURN QUERY SELECT 'refused', prior.line_id;
            RETURN;
        END IF;
    END IF;

    SELECT l.line_id INTO held
    FROM brain.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND l.state IN ('current', 'contested')
        AND memory.fold(l.text) = memory.fold(write_line.text)
    ORDER BY l.line_id
    LIMIT 1;
    IF held IS NULL AND write_line.keeps IS NULL THEN
        alike := brain.similar_line(write_line.page, write_line.who, write_line.text, write_line.replaces);
        IF alike IS NOT NULL THEN
            RETURN QUERY SELECT 'similar', alike;
            RETURN;
        END IF;
    END IF;

    IF held IS NOT NULL THEN
        IF write_line.use_state = 'used' THEN
            UPDATE brain.lines AS l SET use_state = 'used' WHERE l.line_id = held AND l.use_state = 'read';
        END IF;
        made := held;
    ELSE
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
    SELECT DISTINCT made, s.message_id, page_owner, write_line.at
    FROM unnest(write_line.sources) AS s(message_id)
    ON CONFLICT DO NOTHING;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id, seen, span_id)
    SELECT DISTINCT made, s.message_id, page_owner, write_line.at, p.span_id
    FROM unnest(write_line.spans) AS c(span_id)
    JOIN memory.spans AS p ON p.span_id = c.span_id
    JOIN memory.sources AS s ON s.source_id = p.source_id
    ON CONFLICT DO NOTHING;
    INSERT INTO brain.line_events (line_id, kind, sources, channel_source, after)
    VALUES (made, CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, write_line.sources,
            write_line.channel_source, left(write_line.text, 300));

    IF write_line.replaces IS NOT NULL AND write_line.replaces <> made THEN
        UPDATE brain.lines SET state = 'replaced', replaced_by = made, contested_with = NULL
        WHERE line_id = prior.line_id;
        UPDATE brain.lines SET state = 'current', contested_with = NULL WHERE line_id = prior.contested_with;
        INSERT INTO brain.line_events (line_id, kind, sources, channel_source, before)
        VALUES (prior.line_id, 'replaced', write_line.sources, write_line.channel_source, left(prior.text, 300));
        PERFORM brain.stale_compiled(prior.page_slug);
    END IF;
    RETURN QUERY SELECT CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, made;
END $$;

REVOKE ALL ON FUNCTION brain.check_sources(bigint[]), brain.person_said(bigint[]), brain.stale_compiled(text),
    brain.similar_line(text, text, text, bigint),
    brain.write_line(text, text, date, text, bigint[], bigint, bigint[], text, bigint, bigint) FROM PUBLIC;

-- One line on *page* or about *who*, drawn from *sources* and from *spans*: brain.write_line with no channel source.
-- Nobody is there to answer similar, so a similar line is kept beside the new one: dropping the new one could lose a
-- correction. The new line's id, else NULL.
CREATE OR REPLACE FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[],
                                          spans bigint[] DEFAULT '{}', use_state text DEFAULT 'used') RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    SELECT * INTO written
    FROM brain.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                          add_line.spans, add_line.use_state, NULL, NULL);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM brain.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                              add_line.spans, add_line.use_state, NULL, written.line_id);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $$;

-- One line drawn from channel message *source*, under add_line's page, repeated-text and similar-text rules. Every
-- channel message is external, so the line is too.
CREATE OR REPLACE FUNCTION brain.add_channel_line(page text, who text, at date, text text, source bigint)
    RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    SELECT * INTO written
    FROM brain.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                          '{}', add_channel_line.source, '{}', 'used', NULL, NULL);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM brain.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                              '{}', add_channel_line.source, '{}', 'used', NULL, written.line_id);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $$;

-- The add functions no longer call it.
DROP FUNCTION brain.write_line(text, text, date, text, bigint[], bigint, bigint[], text);

-- What an agent keeps of the person's message *source*: brain.write_line on *page* with that one source and no channel
-- source. Its outcome is the caller's to answer.
CREATE FUNCTION brain.remember_line(page text, at date, text text, source bigint, replaces bigint, keeps bigint)
    RETURNS TABLE (outcome text, line_id bigint)
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT written.outcome, written.line_id
    FROM brain.write_line(remember_line.page, NULL, remember_line.at, remember_line.text,
                          ARRAY[remember_line.source], NULL, '{}', 'used', remember_line.replaces,
                          remember_line.keeps) AS written;
END;

-- Ends a shown *line* the caller reads for *reason*, a code, caused by *sources*; a contested partner goes back to
-- current. A protected line the person did not say to end writes refused and stays: false. Any other line raises.
CREATE FUNCTION brain.end_line(line bigint, reason text, sources bigint[]) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    prior brain.lines;
BEGIN
    PERFORM brain.check_sources(end_line.sources);
    SELECT l.* INTO prior
    FROM brain.lines AS l
    WHERE l.line_id = end_line.line AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.state IN ('current', 'contested')
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is not a shown line the caller reads', end_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF (prior.grade = 'owner' OR prior.in_file) AND NOT brain.person_said(end_line.sources) THEN
        INSERT INTO brain.line_events (line_id, kind, reason, sources, before)
        VALUES (prior.line_id, 'refused', 'owner_line', end_line.sources, left(prior.text, 300));
        RETURN false;
    END IF;
    UPDATE brain.lines SET state = 'ended', ended_at = now(), end_reason = end_line.reason, contested_with = NULL
    WHERE line_id = prior.line_id;
    UPDATE brain.lines SET state = 'current', contested_with = NULL WHERE line_id = prior.contested_with;
    INSERT INTO brain.line_events (line_id, kind, reason, sources, before)
    VALUES (prior.line_id, 'ended', end_line.reason, end_line.sources, left(prior.text, 300));
    PERFORM brain.stale_compiled(prior.page_slug);
    RETURN true;
END $$;

-- Two different current lines of one place that the caller reads, *line* and *other*, contest each other, caused by
-- *sources*. Anything else raises.
CREATE FUNCTION brain.contest_lines(line bigint, other bigint, sources bigint[]) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
BEGIN
    PERFORM brain.check_sources(contest_lines.sources);
    PERFORM 1
    FROM brain.lines AS a, brain.lines AS b
    WHERE a.line_id = contest_lines.line AND b.line_id = contest_lines.other AND a.line_id <> b.line_id
        AND a.state = 'current' AND b.state = 'current'
        AND a.agent_id IN ('*', public.lina_current_agent()) AND b.agent_id IN ('*', public.lina_current_agent())
        AND (a.page_slug = b.page_slug OR (a.page_slug IS NULL AND b.page_slug IS NULL AND a.who = b.who))
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'lines % and % are not two current lines of one place that the caller reads',
            contest_lines.line, contest_lines.other
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE brain.lines
    SET state = 'contested',
        contested_with = CASE WHEN line_id = contest_lines.line THEN contest_lines.other ELSE contest_lines.line END
    WHERE line_id IN (contest_lines.line, contest_lines.other);
    INSERT INTO brain.line_events (line_id, kind, sources, before)
    SELECT l.line_id, 'contested', contest_lines.sources, left(l.text, 300)
    FROM brain.lines AS l WHERE l.line_id IN (contest_lines.line, contest_lines.other);
END $$;

REVOKE ALL ON FUNCTION brain.remember_line(text, date, text, bigint, bigint, bigint),
    brain.end_line(bigint, text, bigint[]), brain.contest_lines(bigint, bigint, bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.remember_line(text, date, text, bigint, bigint, bigint),
    brain.end_line(bigint, text, bigint[]), brain.contest_lines(bigint, bigint, bigint[]) TO lina_app;

-- As 0157, and a line is found only while it is shown: a replaced or ended line is no hit, on either leg.
CREATE OR REPLACE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM memory.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM memory.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM memory.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM brain.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent()) AND l.state IN ('current', 'contested')
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM brain.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM work.goals AS g
                     WHERE strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM work.todos AS t
                     WHERE strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                         nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM work.decisions AS d
                     WHERE strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN memory.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
        UNION ALL
        -- Midnight UTC, whatever the session's time zone: the tool prints the date in UTC.
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, lined.terms,
            l.line_id
        FROM lined JOIN brain.lines AS l USING (line_id)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, paged.terms,
            p.page_id
        FROM paged JOIN brain.pages AS p USING (slug)
        UNION ALL
        SELECT 'goal:' || g.goal_id, 'goal', g.changed_at, 'agent',
            concat_ws(' ', g.title, g.direction, nullif(g.line, '')), goaled.terms, 0::bigint
        FROM goaled JOIN work.goals AS g USING (goal_id)
        UNION ALL
        SELECT 'todo:' || t.todo_id, 'todo', t.state_at,
            CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
            concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, '')),
            todoed.terms, 0::bigint
        FROM todoed JOIN work.todos AS t USING (todo_id)
        UNION ALL
        SELECT 'decision:' || d.decision_id, 'decision', d.at,
            CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
            coalesce(d.sentence, d.data::text), decided.terms, d.decision_id
        FROM decided JOIN work.decisions AS d USING (decision_id)
    ), lexical AS (
        SELECT hits.ref, hits.kind, hits.at, hits.grade, hits.body,
            row_number() OVER (ORDER BY hits.terms DESC, hits.at DESC, hits.kind, hits.id DESC, hits.ref) AS lex_rank
        FROM hits
        ORDER BY lex_rank
        LIMIT 50
    ), near AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector AS distance
        FROM vec.embeddings AS e
        WHERE search.query_vector IS NOT NULL AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page') AND e.agent_id IN ('*', public.lina_current_agent())
            -- Before the limit: a replaced or ended line keeps its vector, and must not take a current line's place.
            AND (e.kind <> 'line' OR EXISTS (SELECT 1 FROM brain.lines AS l
                                             WHERE l.line_id = e.item_id AND l.state IN ('current', 'contested')))
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near JOIN memory.messages AS m ON near.kind = 'msg' AND m.message_id = near.item_id
        WHERE m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near JOIN memory.summaries AS s ON near.kind = 'sum' AND s.summary_id = near.item_id
        WHERE s.agent_id = public.lina_current_agent()
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near JOIN brain.lines AS l ON near.kind = 'line' AND l.line_id = near.item_id
        WHERE l.agent_id IN ('*', public.lina_current_agent())
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near JOIN brain.pages AS p ON near.kind = 'page' AND p.page_id = near.item_id
        WHERE p.agent_id IN ('*', public.lina_current_agent())
    ), legs AS (
        SELECT lexical.ref, lexical.kind, lexical.at, lexical.grade, lexical.body, lexical.lex_rank AS rank
        FROM lexical
        UNION ALL
        SELECT meant.ref, meant.kind, meant.at, meant.grade, meant.body,
            row_number() OVER (ORDER BY meant.distance, meant.ref) AS vec_rank
        FROM meant
    ), fused AS (
        SELECT legs.ref, legs.kind, legs.at, legs.grade, legs.body,
            sum(1.0 / (60 + legs.rank))::double precision AS score
        FROM legs
        GROUP BY legs.ref, legs.kind, legs.at, legs.grade, legs.body
    )
    SELECT fused.ref, fused.kind, fused.at, fused.grade, memory.excerpt(fused.body, wanted.terms), fused.score
    FROM fused, wanted
    ORDER BY fused.score DESC, fused.at DESC, fused.kind, fused.ref
    LIMIT least(greatest(n, 1), 50);
END;
