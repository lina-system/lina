-- Rollback after exporting any agent pages: restore the page type check from 0014, the person
-- page function and matching_pages from 0191 in memory and write_line from 0292, then drop memory.page_of(text, boolean).
ALTER TABLE memory.pages DROP CONSTRAINT pages_type_check,
    ADD CONSTRAINT pages_type_check CHECK (
        type IN ('person', 'organization', 'project', 'program', 'concept', 'idea', 'source', 'meeting', 'writing')
        OR (type = 'agent' AND path IS NULL AND person IS NULL)
    );

CREATE OR REPLACE FUNCTION memory.matching_pages(kind text, name text, codes text[], owner text) RETURNS SETOF text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH given AS (
        SELECT coalesce(array_agg(DISTINCT memory.name_key(c)), '{}') AS codes
        FROM unnest(matching_pages.codes) AS c
    ), wanted AS (
        SELECT memory.name_key(matching_pages.name) AS key
    ), open AS (
        SELECT p.slug, p.title, memory.all_codes(p.codes, p.person) AS codes
        FROM memory.pages AS p, given
        WHERE p.type = matching_pages.kind AND p.agent_id = matching_pages.owner
            AND (p.type <> 'agent' OR p.title COLLATE "C" = matching_pages.name)
            AND NOT EXISTS (
                SELECT 1 FROM unnest(memory.all_codes(p.codes, p.person)) AS held(code)
                WHERE EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                              WHERE split_part(g.code, ':', 1) = split_part(held.code, ':', 1))
                    AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                                    WHERE g.code = ANY (memory.all_codes(p.codes, p.person))
                                        AND split_part(g.code, ':', 1) = split_part(held.code, ':', 1)))
    ), by_code AS (
        SELECT open.slug FROM open, given WHERE open.codes && given.codes
    ), wanted_name AS (
        SELECT wanted.key FROM wanted, given
        WHERE wanted.key <> ''
            AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code) WHERE g.code LIKE 'person:%')
    ), by_title AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE memory.name_key(open.title) = wanted.key
    ), by_alias AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE EXISTS (SELECT 1 FROM memory.aliases AS a
                      WHERE a.slug = open.slug AND memory.name_key(a.alias) = wanted.key)
    )
    SELECT slug FROM by_code
    UNION ALL
    SELECT slug FROM by_title WHERE NOT EXISTS (SELECT 1 FROM by_code)
    UNION ALL
    SELECT slug FROM by_alias WHERE NOT EXISTS (SELECT 1 FROM by_code) AND NOT EXISTS (SELECT 1 FROM by_title);
END;

DROP FUNCTION memory.person_page(text, boolean);
CREATE FUNCTION memory.page_of(subject text, own boolean) RETURNS text
    LANGUAGE plpgsql STRICT SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    CASE split_part(subject, ':', 1)
        WHEN 'person' THEN RETURN memory.page_for('person', substr(subject, 8), ARRAY[subject], own, true);
        WHEN 'agent' THEN RETURN memory.page_for('agent', substr(subject, 7), '{}', own, true);
        ELSE RAISE EXCEPTION 'a page subject must start with person: or agent:' USING ERRCODE = 'invalid_parameter_value';
    END CASE;
END $$;
REVOKE ALL ON FUNCTION memory.page_of(text, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.page_of(text, boolean) TO lina_app;

CREATE OR REPLACE FUNCTION memory.write_line(
    page text,
    who text,
    at date,
    text text,
    sources bigint[],
    channel_source bigint,
    spans bigint[],
    use_state text,
    replaces bigint,
    keeps bigint,
    subject_key text DEFAULT NULL
)
 RETURNS TABLE(outcome text, line_id bigint)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    page_owner text := '*';
    page_type text;
    prior memory.lines;
    earlier memory.lines;
    rival memory.lines;
    held_row memory.lines;
    alike bigint;
    held bigint;
    split_held bigint;
    made bigint;
    norm_subject text := nullif(btrim(write_line.subject_key), '');
    effective_subject text;
    effective_at date := write_line.at;
    reconcile boolean := false;
    has_newer boolean := false;
BEGIN
    IF write_line.use_state IS NULL OR write_line.use_state NOT IN ('read', 'used') THEN
        RAISE EXCEPTION 'use_state % is neither read nor used', write_line.use_state
            USING ERRCODE = 'check_violation';
    END IF;
    IF write_line.page IS NOT NULL THEN
        SELECT p.agent_id, p.type INTO page_owner, page_type FROM memory.pages AS p WHERE p.slug = write_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()), false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', write_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    PERFORM memory.check_sources(write_line.sources);
    IF page_owner = '*' AND page_type = 'agent'
       AND (write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0
            OR NOT memory.person_said(write_line.sources)
            OR EXISTS (SELECT 1 FROM talk.messages AS m WHERE m.message_id = ANY(write_line.sources)
                       AND (m.role IS DISTINCT FROM 'user' OR m.source <> 'agent'))) THEN
        RAISE EXCEPTION 'each source on a shared agent page must be the person''s own message'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(write_line.spans) AS c(span_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.spans AS p
                                 WHERE p.span_id = c.span_id AND p.agent_id = public.lina_current_agent())) THEN
        RAISE EXCEPTION 'a span of the line is not a passage of a source of the caller'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF write_line.replaces IS NOT NULL THEN
        SELECT l.* INTO prior
        FROM memory.lines AS l
        WHERE l.line_id = write_line.replaces AND l.agent_id IN ('*', public.lina_current_agent())
            AND (l.page_slug = write_line.page
                 OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who)
                 -- A card shows the lines of a person's marked files beside those of the person's shared page, and
                 -- a file takes no line from here: the line that corrects one goes on the shared page.
                 OR EXISTS (SELECT 1 FROM memory.pages AS file, memory.pages AS shared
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
        AND NOT EXISTS (SELECT 1 FROM memory.lines AS l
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
        IF (prior.grade = 'owner' OR prior.in_file) AND NOT memory.person_said(write_line.sources) THEN
            INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
            VALUES (prior.line_id, 'refused', 'owner_line', write_line.sources, write_line.channel_source,
                    left(prior.text, 300));
            RETURN QUERY SELECT 'refused', prior.line_id;
            RETURN;
        END IF;
        IF norm_subject IS NULL AND prior.subject_key IS NOT NULL THEN
            norm_subject := nullif(btrim(prior.subject_key), '');
        END IF;
    END IF;

    SELECT l.* INTO held_row
    FROM memory.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.state IN ('current', 'contested')
        AND memory.fold(l.text) = memory.fold(write_line.text)
        AND (norm_subject IS NULL
             OR l.subject_key IS NULL
             OR memory.fold(l.subject_key) = memory.fold(norm_subject))
    ORDER BY CASE WHEN norm_subject IS NOT NULL AND l.subject_key IS NOT NULL THEN 0 ELSE 1 END, l.line_id
    LIMIT 1
    FOR UPDATE;
    IF FOUND THEN
        effective_subject := coalesce(norm_subject, nullif(btrim(held_row.subject_key), ''));
        IF write_line.page IS NOT NULL
            AND effective_subject IS NOT NULL
            AND write_line.at > held_row.at
            AND NOT ((held_row.grade = 'owner' OR held_row.in_file) AND NOT memory.person_said(write_line.sources))
        THEN
            IF held_row.subject_key IS NULL AND norm_subject IS NOT NULL THEN
                UPDATE memory.lines SET subject_key = norm_subject WHERE line_id = held_row.line_id;
            END IF;
            -- Preserve held_row.at for refinement-history restoration by inserting a newer row and superseding held_row.
            split_held := held_row.line_id;
            held := NULL;
        ELSE
            held := held_row.line_id;
        END IF;
    ELSE
        effective_subject := norm_subject;
    END IF;
    IF held IS NULL AND write_line.keeps IS NULL
        AND NOT (
            effective_subject IS NOT NULL AND write_line.page IS NOT NULL AND EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.page_slug = write_line.page
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.state IN ('current', 'contested')
                    AND l.subject_key IS NOT NULL
                    AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                    AND (memory.fold(l.text) <> memory.fold(write_line.text) OR l.at < write_line.at)
            )
        )
    THEN
        alike := memory.similar_line(write_line.page, write_line.who, write_line.text, write_line.replaces);
        IF alike IS NOT NULL THEN
            RETURN QUERY SELECT 'similar', alike;
            RETURN;
        END IF;
    END IF;

    IF held IS NOT NULL THEN
        IF write_line.use_state = 'used' THEN
            UPDATE memory.lines AS l SET use_state = 'used' WHERE l.line_id = held AND l.use_state = 'read';
        END IF;
        made := held;
        IF write_line.page IS NOT NULL AND effective_subject IS NOT NULL THEN
            IF held_row.subject_key IS NULL AND norm_subject IS NOT NULL THEN
                UPDATE memory.lines SET subject_key = norm_subject WHERE line_id = held;
                reconcile := true;
            END IF;
            effective_at := held_row.at;
        END IF;
    ELSE
        INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text, use_state, subject_key)
        VALUES (page_owner, write_line.page, write_line.who, write_line.at,
                CASE WHEN write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0 THEN 'external'
                     ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                           FROM talk.messages AS m WHERE m.message_id = ANY (write_line.sources))
                END,
                write_line.text, write_line.use_state, effective_subject)
        RETURNING line_id INTO made;
        IF write_line.channel_source IS NOT NULL THEN
            INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
        END IF;
        effective_at := write_line.at;
        reconcile := effective_subject IS NOT NULL AND write_line.page IS NOT NULL;
    END IF;
    INSERT INTO memory.line_sources (line_id, message_id, agent_id, seen)
    SELECT DISTINCT made, s.message_id, page_owner, write_line.at
    FROM unnest(write_line.sources) AS s(message_id)
    ON CONFLICT DO NOTHING;
    INSERT INTO memory.line_sources (line_id, message_id, agent_id, seen, span_id)
    SELECT DISTINCT made, s.message_id, page_owner, write_line.at, p.span_id
    FROM unnest(write_line.spans) AS c(span_id)
    JOIN memory.spans AS p ON p.span_id = c.span_id
    JOIN memory.sources AS s ON s.source_id = p.source_id
    ON CONFLICT DO NOTHING;
    INSERT INTO memory.line_events (line_id, kind, sources, channel_source, after)
    VALUES (made, CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, write_line.sources,
            write_line.channel_source, left(write_line.text, 300));

    IF write_line.replaces IS NOT NULL AND write_line.replaces <> made THEN
        UPDATE memory.lines SET state = 'replaced', replaced_by = made, contested_with = NULL
        WHERE line_id = prior.line_id;
        UPDATE memory.lines AS l
        SET state = CASE
                WHEN EXISTS (
                    SELECT 1 FROM memory.lines AS o
                    WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                        AND o.state = 'contested'
                        AND (o.contested_with = l.line_id
                             OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                 AND o.page_slug = l.page_slug
                                 AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                 AND o.at = l.at))
                ) THEN 'contested'
                ELSE 'current'
            END,
            contested_with = (
                SELECT o.line_id FROM memory.lines AS o
                WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                    AND o.state = 'contested'
                    AND (o.contested_with = l.line_id
                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                             AND o.page_slug = l.page_slug
                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                             AND o.at = l.at))
                ORDER BY o.line_id LIMIT 1
            )
        WHERE l.state = 'contested'
            AND (l.line_id = prior.contested_with OR l.contested_with = prior.line_id);
        INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
        VALUES (prior.line_id, 'replaced', write_line.sources, write_line.channel_source, left(prior.text, 300));
        PERFORM memory.stale_compiled(prior.page_slug);
    END IF;
    IF reconcile AND effective_subject IS NOT NULL AND write_line.page IS NOT NULL THEN
        SELECT EXISTS (
            SELECT 1 FROM memory.lines AS l
            WHERE l.page_slug = write_line.page
                AND l.line_id <> made
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.state IN ('current', 'contested')
                AND l.subject_key IS NOT NULL
                AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                AND memory.fold(l.text) <> memory.fold(write_line.text)
                AND l.at > effective_at
        ) INTO has_newer;

        IF has_newer THEN
            IF held IS NULL
                OR NOT ((held_row.grade = 'owner' OR held_row.in_file) AND NOT memory.person_said(write_line.sources))
            THEN
                UPDATE memory.lines
                SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                WHERE line_id = made;
                INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                VALUES (made, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                        left(write_line.text, 300));
            END IF;
            IF split_held IS NOT NULL THEN
                UPDATE memory.lines
                SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                WHERE line_id = split_held AND state IN ('current', 'contested');
                IF FOUND THEN
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (split_held, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                            left(held_row.text, 300));
                END IF;
            END IF;
        ELSE
            FOR earlier IN
                SELECT l.*
                FROM memory.lines AS l
                WHERE l.page_slug = write_line.page
                    AND l.line_id <> made
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.state IN ('current', 'contested')
                    AND l.subject_key IS NOT NULL
                    AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                    AND l.at < effective_at
                ORDER BY l.line_id
                FOR UPDATE
            LOOP
                IF (earlier.grade = 'owner' OR earlier.in_file) AND NOT memory.person_said(write_line.sources) THEN
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (earlier.line_id, 'refused', 'owner_line', write_line.sources, write_line.channel_source,
                            left(earlier.text, 300));
                ELSE
                    UPDATE memory.lines
                    SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
                    WHERE line_id = earlier.line_id;
                    UPDATE memory.lines AS l
                    SET state = CASE
                            WHEN EXISTS (
                                SELECT 1 FROM memory.lines AS o
                                WHERE o.line_id <> l.line_id AND o.line_id <> earlier.line_id
                                    AND o.state = 'contested'
                                    AND (o.contested_with = l.line_id
                                         OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                             AND o.page_slug = l.page_slug
                                             AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                             AND o.at = l.at))
                            ) THEN 'contested'
                            ELSE 'current'
                        END,
                        contested_with = (
                            SELECT o.line_id FROM memory.lines AS o
                            WHERE o.line_id <> l.line_id AND o.line_id <> earlier.line_id
                                AND o.state = 'contested'
                                AND (o.contested_with = l.line_id
                                     OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                         AND o.page_slug = l.page_slug
                                         AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                         AND o.at = l.at))
                            ORDER BY o.line_id LIMIT 1
                        )
                    WHERE l.state = 'contested'
                        AND (l.line_id = earlier.contested_with OR l.contested_with = earlier.line_id);
                    INSERT INTO memory.line_events (line_id, kind, reason, sources, channel_source, before)
                    VALUES (earlier.line_id, 'ended', 'superseded', write_line.sources, write_line.channel_source,
                            left(earlier.text, 300));
                    PERFORM memory.stale_compiled(write_line.page);
                END IF;
            END LOOP;

            SELECT l.* INTO rival
            FROM memory.lines AS l
            WHERE l.page_slug = write_line.page
                AND l.line_id <> made
                AND l.agent_id IN ('*', public.lina_current_agent())
                AND l.state IN ('current', 'contested')
                AND l.subject_key IS NOT NULL
                AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                AND memory.fold(l.text) <> memory.fold(write_line.text)
                AND l.at = effective_at
            ORDER BY l.line_id
            LIMIT 1
            FOR UPDATE;
            IF FOUND THEN
                UPDATE memory.lines
                SET state = 'contested', contested_with = rival.line_id
                WHERE line_id = made;
                INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
                VALUES (made, 'contested', write_line.sources, write_line.channel_source,
                        left(write_line.text, 300));

                WITH promoted AS (
                    UPDATE memory.lines AS l
                    SET state = 'contested', contested_with = made
                    WHERE l.page_slug = write_line.page
                        AND l.line_id <> made
                        AND l.agent_id IN ('*', public.lina_current_agent())
                        AND l.state = 'current'
                        AND l.subject_key IS NOT NULL
                        AND memory.fold(l.subject_key) = memory.fold(effective_subject)
                        AND memory.fold(l.text) <> memory.fold(write_line.text)
                        AND l.at = effective_at
                    RETURNING l.line_id, l.text
                )
                INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
                SELECT p.line_id, 'contested', write_line.sources, write_line.channel_source, left(p.text, 300)
                FROM promoted AS p;

                PERFORM memory.stale_compiled(write_line.page);
            END IF;
        END IF;
    END IF;
    RETURN QUERY SELECT CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, made;
END $function$;
