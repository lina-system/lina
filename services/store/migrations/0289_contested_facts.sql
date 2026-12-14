-- Contested facts and subject keys on memory.lines (lina#152).
-- Lines on the same page with the same subject key and different values reconcile by date:
-- a strictly earlier-dated line ends with end_reason = 'superseded'; lines of the same date
-- both stay as 'contested', each pointing to the other.
-- memory.line_trust_evidence exposes the grade, source standing, publication date, and
-- independent source count needed to rank a contested pair without widening table grants.
-- Rollback: DROP FUNCTION memory.line_trust_evidence(bigint[]);
--   recreate memory.add_line, memory.add_channel_line, memory.remember_line, and
--   memory.write_line without subject_key as in 0206_domain_schemas.sql;
--   DROP INDEX memory.lines_page_subject;
--   ALTER TABLE memory.lines DROP COLUMN subject_key;

ALTER TABLE memory.lines
    ADD COLUMN subject_key text CHECK (subject_key IS NULL OR btrim(subject_key) <> '');

CREATE INDEX lines_page_subject ON memory.lines (page_slug, memory.fold(subject_key))
    WHERE page_slug IS NOT NULL AND subject_key IS NOT NULL AND state IN ('current', 'contested');

CREATE FUNCTION memory.write_line(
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
    prior memory.lines;
    earlier memory.lines;
    rival memory.lines;
    held_row memory.lines;
    alike bigint;
    held bigint;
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
        SELECT p.agent_id INTO page_owner FROM memory.pages AS p WHERE p.slug = write_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()), false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', write_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    PERFORM memory.check_sources(write_line.sources);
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
    END IF;

    SELECT l.* INTO held_row
    FROM memory.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.state IN ('current', 'contested')
        AND memory.fold(l.text) = memory.fold(write_line.text)
    ORDER BY l.line_id
    LIMIT 1
    FOR UPDATE;
    IF FOUND THEN
        held := held_row.line_id;
    END IF;
    IF held IS NULL AND write_line.keeps IS NULL
        AND NOT (
            norm_subject IS NOT NULL AND write_line.page IS NOT NULL AND EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.page_slug = write_line.page
                    AND l.agent_id IN ('*', public.lina_current_agent())
                    AND l.state IN ('current', 'contested')
                    AND l.subject_key IS NOT NULL
                    AND memory.fold(l.subject_key) = memory.fold(norm_subject)
                    AND memory.fold(l.text) <> memory.fold(write_line.text)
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
        effective_subject := coalesce(norm_subject, nullif(btrim(held_row.subject_key), ''));
        IF write_line.page IS NOT NULL AND effective_subject IS NOT NULL THEN
            IF held_row.subject_key IS NULL AND norm_subject IS NOT NULL THEN
                UPDATE memory.lines SET subject_key = norm_subject WHERE line_id = held;
                reconcile := true;
            END IF;
            IF write_line.at > held_row.at THEN
                effective_at := write_line.at;
                reconcile := true;
                UPDATE memory.lines
                SET at = write_line.at,
                    state = CASE WHEN state = 'contested' THEN 'current' ELSE state END,
                    contested_with = CASE WHEN state = 'contested' THEN NULL ELSE contested_with END
                WHERE line_id = held;
                IF held_row.state = 'contested' THEN
                    UPDATE memory.lines AS l
                    SET state = CASE
                            WHEN EXISTS (
                                SELECT 1 FROM memory.lines AS o
                                WHERE o.line_id <> l.line_id AND o.line_id <> held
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
                            WHERE o.line_id <> l.line_id AND o.line_id <> held
                                AND o.state = 'contested'
                                AND (o.contested_with = l.line_id
                                     OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                                         AND o.page_slug = l.page_slug
                                         AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                                         AND o.at = l.at))
                            ORDER BY o.line_id LIMIT 1
                        )
                    WHERE l.state = 'contested'
                        AND (l.line_id = held_row.contested_with OR l.contested_with = held);
                END IF;
                PERFORM memory.stale_compiled(write_line.page);
            ELSE
                effective_at := held_row.at;
            END IF;
        END IF;
    ELSE
        INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text, use_state, subject_key)
        VALUES (page_owner, write_line.page, write_line.who, write_line.at,
                CASE WHEN write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0 THEN 'external'
                     ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                           FROM talk.messages AS m WHERE m.message_id = ANY (write_line.sources))
                END,
                write_line.text, write_line.use_state, norm_subject)
        RETURNING line_id INTO made;
        IF write_line.channel_source IS NOT NULL THEN
            INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
        END IF;
        effective_subject := norm_subject;
        effective_at := write_line.at;
        reconcile := norm_subject IS NOT NULL AND write_line.page IS NOT NULL;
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
    ELSIF reconcile AND effective_subject IS NOT NULL AND write_line.page IS NOT NULL THEN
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
                    AND memory.fold(l.text) <> memory.fold(write_line.text)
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

REVOKE ALL ON FUNCTION memory.write_line(
    text, text, date, text, bigint[], bigint, bigint[], text, bigint, bigint, text
) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.add_line(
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
BEGIN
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

DROP FUNCTION memory.add_line(text, text, date, text, bigint[], bigint[], text);
REVOKE ALL ON FUNCTION memory.add_line(text, text, date, text, bigint[], bigint[], text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.add_line(text, text, date, text, bigint[], bigint[], text, text) TO lina_app;

CREATE FUNCTION memory.add_channel_line(
    page text,
    who text,
    at date,
    text text,
    source bigint,
    subject_key text DEFAULT NULL
)
 RETURNS bigint
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    written record;
BEGIN
    SELECT * INTO written
    FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                           '{}', add_channel_line.source, '{}', 'used', NULL, NULL, add_channel_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                               '{}', add_channel_line.source, '{}', 'used', NULL, written.line_id,
                               add_channel_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;

DROP FUNCTION memory.add_channel_line(text, text, date, text, bigint);
REVOKE ALL ON FUNCTION memory.add_channel_line(text, text, date, text, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.add_channel_line(text, text, date, text, bigint, text) TO lina_app;

CREATE FUNCTION memory.remember_line(
    page text,
    at date,
    text text,
    source bigint,
    replaces bigint,
    keeps bigint,
    subject_key text DEFAULT NULL
)
 RETURNS TABLE(outcome text, line_id bigint)
 LANGUAGE sql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
BEGIN ATOMIC
    SELECT written.outcome, written.line_id
    FROM memory.write_line(remember_line.page, NULL, remember_line.at, remember_line.text,
                           ARRAY[remember_line.source], NULL, '{}', 'used', remember_line.replaces,
                           remember_line.keeps, remember_line.subject_key) AS written;
END;

DROP FUNCTION memory.remember_line(text, date, text, bigint, bigint, bigint);
REVOKE ALL ON FUNCTION memory.remember_line(text, date, text, bigint, bigint, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.remember_line(text, date, text, bigint, bigint, bigint, text) TO lina_app;

DROP FUNCTION memory.write_line(text, text, date, text, bigint[], bigint, bigint[], text, bigint, bigint);

CREATE FUNCTION memory.line_trust_evidence(ids bigint[])
 RETURNS TABLE(
    line_id bigint,
    grade text,
    at date,
    standing text,
    published_on date,
    independent_sources bigint
 )
 LANGUAGE sql
 STABLE
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
BEGIN ATOMIC
    SELECT l.line_id,
        l.grade,
        l.at,
        (
            SELECT s.standing
            FROM memory.line_sources AS ls
            JOIN memory.spans AS sp ON sp.span_id = ls.span_id
            JOIN memory.sources AS s ON s.source_id = sp.source_id
            JOIN talk.messages AS m ON m.message_id = ls.message_id
            WHERE ls.line_id = l.line_id
                AND m.forgotten_at IS NULL
                AND s.standing IS NOT NULL
            ORDER BY CASE s.standing
                WHEN 'official' THEN 4
                WHEN 'first_hand' THEN 3
                WHEN 'secondary' THEN 2
                WHEN 'anonymous' THEN 1
                ELSE 0
            END DESC
            LIMIT 1
        ) AS standing,
        (
            SELECT max(s.published_on)
            FROM memory.line_sources AS ls
            JOIN memory.spans AS sp ON sp.span_id = ls.span_id
            JOIN memory.sources AS s ON s.source_id = sp.source_id
            JOIN talk.messages AS m ON m.message_id = ls.message_id
            WHERE ls.line_id = l.line_id
                AND m.forgotten_at IS NULL
        ) AS published_on,
        (
            SELECT count(DISTINCT src_key)::bigint
            FROM (
                SELECT CASE
                    WHEN ls.span_id IS NOT NULL THEN 'source:' || coalesce(s.origin, ls.span_id::text)
                    ELSE coalesce('conversation:' || m.conversation_id, 'msg:' || m.message_id::text)
                END AS src_key
                FROM memory.line_sources AS ls
                JOIN talk.messages AS m ON m.message_id = ls.message_id
                LEFT JOIN memory.spans AS sp ON sp.span_id = ls.span_id
                LEFT JOIN memory.sources AS s ON s.source_id = sp.source_id
                WHERE ls.line_id = l.line_id
                    AND m.forgotten_at IS NULL
                UNION
                SELECT 'channel:' || r.room_id::text AS src_key
                FROM memory.line_channel_sources AS cs
                JOIN memory.channel_messages AS cm ON cm.message_id = cs.message_id
                JOIN memory.channel_rooms AS r ON r.room_id = cm.room_id
                WHERE cs.line_id = l.line_id
                    AND cm.live
                    AND NOT r.left_out
            ) AS distinct_sources
        ) AS independent_sources
    FROM memory.lines AS l
    WHERE l.line_id = ANY(ids)
        AND l.agent_id IN ('*', public.lina_current_agent());
END;

REVOKE ALL ON FUNCTION memory.line_trust_evidence(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.line_trust_evidence(bigint[]) TO lina_app;
