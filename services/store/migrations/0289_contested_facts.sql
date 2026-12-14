-- Contested facts and subject keys on memory.lines (lina#152).
-- Lines on the same page with the same subject key and different values reconcile by date:
-- a strictly earlier-dated line ends with end_reason = 'superseded'; lines of the same date
-- both stay as 'contested', each pointing to the other.
-- memory.line_trust_evidence exposes the grade, source standing, publication date, and
-- independent source count needed to rank a contested pair without widening table grants.
-- Rollback: DROP FUNCTION memory.line_trust_evidence(bigint[]);
--   restore memory.partner_gone from 0197_line_states.sql, memory.end_line from
--   0206_domain_schemas.sql, and memory.capture_refinement_baseline,
--   memory.prepare_refinement, and memory.accept_refinement from 0274_brain_history.sql;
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
        AND (norm_subject IS NULL
             OR l.subject_key IS NULL
             OR memory.fold(l.subject_key) = memory.fold(norm_subject))
    ORDER BY CASE WHEN norm_subject IS NOT NULL AND l.subject_key IS NOT NULL THEN 0 ELSE 1 END, l.line_id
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
        AND l.state IN ('current', 'contested')
        AND l.agent_id IN ('*', public.lina_current_agent());
END;

REVOKE ALL ON FUNCTION memory.line_trust_evidence(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.line_trust_evidence(bigint[]) TO lina_app;

-- Preserve remaining contests when one member of a 3+ same-date contested group is deleted.
CREATE OR REPLACE FUNCTION memory.partner_gone() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
    replacement bigint;
BEGIN
    IF NEW.page_slug IS NOT NULL AND NEW.subject_key IS NOT NULL THEN
        SELECT o.line_id INTO replacement
        FROM memory.lines AS o
        WHERE o.line_id <> NEW.line_id
            AND o.page_slug = NEW.page_slug
            AND o.agent_id IN ('*', NEW.agent_id)
            AND o.state IN ('current', 'contested')
            AND o.subject_key IS NOT NULL
            AND memory.fold(o.subject_key) = memory.fold(NEW.subject_key)
            AND memory.fold(o.text) <> memory.fold(NEW.text)
            AND o.at = NEW.at
        ORDER BY o.line_id
        LIMIT 1;
    END IF;
    IF replacement IS NOT NULL THEN
        NEW.contested_with := replacement;
    ELSE
        NEW.state := 'current';
    END IF;
    RETURN NEW;
END $function$;

-- Reconnect remaining contested peers (or reset a lone survivor to current) when a contested line is ended.
CREATE OR REPLACE FUNCTION memory.end_line(line bigint, reason text, sources bigint[])
 RETURNS boolean
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    prior memory.lines;
BEGIN
    PERFORM memory.check_sources(end_line.sources);
    SELECT l.* INTO prior
    FROM memory.lines AS l
    WHERE l.line_id = end_line.line AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.state IN ('current', 'contested')
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is not a shown line the caller reads', end_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF (prior.grade = 'owner' OR prior.in_file) AND NOT memory.person_said(end_line.sources) THEN
        INSERT INTO memory.line_events (line_id, kind, reason, sources, before)
        VALUES (prior.line_id, 'refused', 'owner_line', end_line.sources, left(prior.text, 300));
        RETURN false;
    END IF;
    UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = end_line.reason, contested_with = NULL
    WHERE line_id = prior.line_id;
    UPDATE memory.lines AS l
    SET state = CASE
            WHEN EXISTS (
                SELECT 1 FROM memory.lines AS o
                WHERE o.line_id <> l.line_id AND o.line_id <> prior.line_id
                    AND o.state = 'contested'
                    AND (o.contested_with = l.line_id
                         OR o.contested_with = prior.line_id
                         OR o.line_id = prior.contested_with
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
                     OR o.contested_with = prior.line_id
                     OR o.line_id = prior.contested_with
                     OR (l.page_slug IS NOT NULL AND l.subject_key IS NOT NULL
                         AND o.page_slug = l.page_slug
                         AND memory.fold(o.subject_key) = memory.fold(l.subject_key)
                         AND o.at = l.at))
            ORDER BY o.line_id LIMIT 1
        )
    WHERE l.state = 'contested'
        AND (l.line_id = prior.contested_with OR l.contested_with = prior.line_id);
    INSERT INTO memory.line_events (line_id, kind, reason, sources, before)
    VALUES (prior.line_id, 'ended', end_line.reason, end_line.sources, left(prior.text, 300));
    PERFORM memory.stale_compiled(prior.page_slug);
    RETURN true;
END $function$;

-- Include every member of a 3+ contested group (both reciprocal pairs and non-reciprocal links)
-- in refinement history baselines, snapshots, and deterministic rollbacks.
CREATE OR REPLACE FUNCTION memory.capture_refinement_baseline() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
    target_page bigint;
    page_key text;
    page_summary text;
    init_lines bigint[];
    init_left bigint[];
    init_right bigint[];
BEGIN
    IF TG_TABLE_NAME = 'pages' THEN
        target_page := NEW.page_id;
        page_key := NEW.slug;
        page_summary := OLD.compiled_truth;
    ELSE
        IF TG_OP = 'INSERT' THEN
            page_key := NEW.page_slug;
        ELSE
            page_key := OLD.page_slug;
        END IF;
        SELECT p.page_id, p.compiled_truth INTO target_page, page_summary
        FROM memory.pages p WHERE p.slug = page_key AND p.agent_id = '*' FOR UPDATE;
        IF NOT FOUND THEN
            IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
        END IF;
    END IF;
    IF EXISTS (SELECT FROM memory.refinement_heads WHERE page_id = target_page) THEN
        IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
    END IF;
    SELECT coalesce(array_agg(l.line_id ORDER BY l.line_id), '{}') INTO init_lines
    FROM memory.lines l
    WHERE l.page_slug = page_key AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
        AND l.state = 'current' AND (l.grade <> 'external' OR l.confirmed);
    SELECT coalesce(array_agg(a.line_id ORDER BY a.line_id, b.line_id), '{}'),
        coalesce(array_agg(b.line_id ORDER BY a.line_id, b.line_id), '{}')
    INTO init_left, init_right
    FROM memory.lines a
    JOIN memory.lines b ON b.line_id = a.contested_with
    WHERE a.page_slug = page_key AND b.page_slug = page_key
        AND a.state = 'contested' AND b.state = 'contested'
        AND ((b.contested_with = a.line_id AND a.line_id < b.line_id)
            OR b.contested_with <> a.line_id)
        AND ((a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner')
            OR (b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'));
    INSERT INTO memory.refinement_heads (
        page_id, initial_summary, initial_lines, initial_contested_left, initial_contested_right, generation, saved
    )
    VALUES (target_page, page_summary, init_lines, init_left, init_right, 0, 0)
    ON CONFLICT (page_id) DO NOTHING;
    IF TG_OP = 'DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF;
END $function$;

CREATE OR REPLACE FUNCTION memory.prepare_refinement(page bigint, version text, ids bigint[], chars integer, revision bigint)
    RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $function$
BEGIN
    INSERT INTO memory.refinement_versions (
        page_id, revision, digest, lines, contested_left, contested_right, hidden, compiled, summary_chars
    )
    SELECT page, revision, version, ids, coalesce(c.lefts, '{}'), coalesce(c.rights, '{}'),
        coalesce(hd.hidden_ids, '{}'), h.compiled, chars
    FROM memory.refinement_heads h
    JOIN memory.pages p ON p.page_id = h.page_id AND p.agent_id = '*'
    LEFT JOIN LATERAL (
        SELECT array_agg(a.line_id ORDER BY a.line_id, b.line_id) AS lefts,
            array_agg(b.line_id ORDER BY a.line_id, b.line_id) AS rights
        FROM memory.lines a
        JOIN memory.lines b ON b.line_id = a.contested_with
        WHERE a.page_slug = p.slug AND b.page_slug = p.slug
            AND a.state = 'contested' AND b.state = 'contested'
            AND ((b.contested_with = a.line_id AND a.line_id < b.line_id)
                OR b.contested_with <> a.line_id)
            AND ((a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner')
                OR (b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'))
    ) c ON true
    LEFT JOIN LATERAL (
        SELECT array_agg(l.line_id ORDER BY l.line_id) AS hidden_ids
        FROM memory.lines l
        WHERE l.page_slug = p.slug AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
            AND l.line_id = ANY(h.initial_lines || h.initial_contested_left || h.initial_contested_right)
            AND l.state IN ('replaced', 'ended')
            AND NOT memory.shared_line_forgotten(l.line_id)
    ) hd ON true
    WHERE h.page_id = page AND h.generation = revision AND ids <@ h.tracked
        AND (chars = 0 OR memory.refinement_can_compile(page))
        AND NOT EXISTS (SELECT FROM memory.lines l WHERE l.line_id = ANY(ids)
                        AND (l.in_file OR l.grade = 'owner' OR (l.grade = 'external' AND NOT l.confirmed)))
        AND NOT EXISTS (SELECT FROM unnest(ids) AS id WHERE memory.shared_line_forgotten(id))
    ON CONFLICT (page_id, digest) DO UPDATE SET
        revision = excluded.revision;
    RETURN FOUND;
END $function$;

CREATE OR REPLACE FUNCTION memory.accept_refinement(page bigint, body text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $function$
DECLARE
    h memory.refinement_heads;
    target memory.refinement_versions;
    prior bigint[];
    prior_hidden bigint[];
    baseline_lines bigint[];
    version text := encode(sha256(convert_to(body, 'UTF8')), 'hex');
    page_key text;
    locked_key text;
BEGIN
    SELECT p.slug INTO page_key FROM memory.pages p WHERE p.page_id = page AND p.agent_id = '*';
    IF NOT FOUND THEN RETURN; END IF;
    PERFORM FROM memory.lines l WHERE l.page_slug = page_key ORDER BY l.line_id FOR UPDATE;
    SELECT p.slug INTO locked_key FROM memory.pages p WHERE p.page_id = page AND p.agent_id = '*' FOR UPDATE;
    IF NOT FOUND OR locked_key IS DISTINCT FROM page_key THEN RETURN; END IF;
    SELECT * INTO h FROM memory.refinement_heads WHERE page_id = page FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    IF body IS NULL THEN
        target.lines := '{}';
        target.contested_left := '{}';
        target.contested_right := '{}';
        target.hidden := '{}';
        target.compiled := false;
        target.summary_chars := 0;
    ELSE
        SELECT * INTO target FROM memory.refinement_versions WHERE page_id = page AND digest = version;
        IF NOT FOUND THEN RETURN; END IF;
    END IF;
    IF target.revision > h.saved THEN
        UPDATE memory.refinement_heads SET digest = version, saved = target.revision WHERE page_id = page;
        RETURN;
    END IF;
    IF h.digest IS NOT DISTINCT FROM version THEN RETURN; END IF;
    SELECT lines || contested_left || contested_right, hidden INTO prior, prior_hidden
    FROM memory.refinement_versions WHERE page_id = page AND digest = h.digest;
    prior := coalesce(prior, '{}');
    prior_hidden := coalesce(prior_hidden, '{}');
    IF body IS NULL THEN
        SELECT coalesce(array_agg(a.line_id ORDER BY a.line_id, b.line_id), '{}'),
            coalesce(array_agg(b.line_id ORDER BY a.line_id, b.line_id), '{}')
        INTO target.contested_left, target.contested_right
        FROM unnest(h.initial_contested_left, h.initial_contested_right) AS pair(left_id, right_id)
        JOIN memory.lines a ON a.line_id = pair.left_id AND a.page_slug = page_key
        JOIN memory.lines b ON b.line_id = pair.right_id AND b.page_slug = page_key
        WHERE (a.line_id = ANY(prior_hidden) OR b.line_id = ANY(prior_hidden)
                OR a.line_id = ANY(prior) OR b.line_id = ANY(prior))
            AND (NOT (a.in_file OR a.grade = 'owner') OR a.state IN ('current', 'contested'))
            AND (NOT (b.in_file OR b.grade = 'owner') OR b.state IN ('current', 'contested'))
            AND (a.grade <> 'external' OR a.confirmed)
            AND (b.grade <> 'external' OR b.confirmed)
            AND NOT memory.shared_line_forgotten(a.line_id)
            AND NOT memory.shared_line_forgotten(b.line_id)
            AND (a.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = a.line_id)
                OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = a.line_id))
            AND (b.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = b.line_id)
                OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = b.line_id));
    END IF;
    SELECT coalesce(array_agg(l.line_id ORDER BY l.line_id), '{}') INTO baseline_lines
    FROM memory.lines l
    WHERE l.line_id = ANY(h.initial_lines || h.initial_contested_left || h.initial_contested_right)
        AND (l.line_id = ANY(prior_hidden) OR l.line_id = ANY(prior))
        AND NOT l.line_id = ANY(target.hidden)
        AND NOT l.line_id = ANY(target.lines)
        AND NOT l.line_id = ANY(target.contested_left)
        AND NOT l.line_id = ANY(target.contested_right)
        AND l.page_slug = page_key
        AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
        AND (l.grade <> 'external' OR l.confirmed)
        AND NOT memory.shared_line_forgotten(l.line_id)
        AND (EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = l.line_id)
            OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = l.line_id));
    target.lines := target.lines || baseline_lines;
    IF EXISTS (
        WITH RECURSIVE successor(origin, line_id, visited) AS (
            SELECT l.line_id, l.replaced_by, ARRAY[l.line_id]
            FROM memory.lines l WHERE l.line_id = ANY(target.lines) AND l.state = 'replaced'
            UNION ALL
            SELECT successor.origin, step.replaced_by, successor.visited || step.line_id
            FROM successor JOIN memory.lines step ON step.line_id = successor.line_id
            WHERE step.page_slug = page_key AND step.agent_id = '*' AND step.state = 'replaced'
                AND NOT (step.line_id = ANY(successor.visited))
        )
        SELECT FROM unnest(target.lines) AS id WHERE NOT EXISTS (
            SELECT FROM memory.lines l WHERE l.line_id = id AND l.page_slug = page_key
                AND l.agent_id = '*' AND l.grade <> 'owner' AND NOT l.in_file
                AND (l.grade <> 'external' OR l.confirmed)
                AND (l.state IN ('current', 'ended', 'contested')
                    OR (l.state = 'replaced' AND EXISTS (
                        SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                        WHERE successor.origin = l.line_id
                            AND (successor.line_id IS NULL
                                OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                    AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                        AND tail.line_id = ANY(prior)
                                        AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND NOT memory.shared_line_forgotten(id)
                AND (EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = id))
        )
    ) THEN
        RETURN;
    END IF;
    IF EXISTS (
        WITH RECURSIVE successor(origin, line_id, visited) AS (
            SELECT l.line_id, l.replaced_by, ARRAY[l.line_id]
            FROM memory.lines l
            WHERE l.line_id = ANY(target.contested_left || target.contested_right)
                AND l.state = 'replaced' AND l.agent_id = '*' AND NOT l.in_file AND l.grade <> 'owner'
            UNION ALL
            SELECT successor.origin, step.replaced_by, successor.visited || step.line_id
            FROM successor JOIN memory.lines step ON step.line_id = successor.line_id
            WHERE step.page_slug = page_key AND step.agent_id = '*' AND step.state = 'replaced'
                AND NOT (step.line_id = ANY(successor.visited))
        )
        SELECT FROM unnest(target.contested_left, target.contested_right) AS pair(left_id, right_id)
        WHERE NOT EXISTS (
            SELECT FROM memory.lines a JOIN memory.lines b ON b.line_id = pair.right_id
            WHERE a.line_id = pair.left_id AND a.page_slug = page_key AND b.page_slug = page_key
                AND (a.state IN ('current', 'ended', 'contested')
                    OR (a.state = 'replaced' AND a.agent_id = '*' AND NOT a.in_file AND a.grade <> 'owner'
                        AND EXISTS (
                            SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                            WHERE successor.origin = a.line_id
                                AND (successor.line_id IS NULL
                                    OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                        AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                            AND tail.line_id = ANY(prior)
                                            AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND (b.state IN ('current', 'ended', 'contested')
                    OR (b.state = 'replaced' AND b.agent_id = '*' AND NOT b.in_file AND b.grade <> 'owner'
                        AND EXISTS (
                            SELECT FROM successor LEFT JOIN memory.lines tail ON tail.line_id = successor.line_id
                            WHERE successor.origin = b.line_id
                                AND (successor.line_id IS NULL
                                    OR (tail.page_slug = page_key AND tail.agent_id = '*'
                                        AND (tail.state = 'ended' OR (tail.state IN ('current', 'contested')
                                            AND tail.line_id = ANY(prior)
                                            AND NOT tail.line_id = ANY(target.lines || target.contested_left || target.contested_right))))))))
                AND (NOT (a.in_file OR a.grade = 'owner') OR a.state IN ('current', 'contested'))
                AND (NOT (b.in_file OR b.grade = 'owner') OR b.state IN ('current', 'contested'))
                AND (a.grade <> 'external' OR a.confirmed)
                AND (b.grade <> 'external' OR b.confirmed)
                AND NOT memory.shared_line_forgotten(a.line_id) AND NOT memory.shared_line_forgotten(b.line_id)
                AND (a.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = a.line_id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = a.line_id))
                AND (b.in_file OR EXISTS (SELECT FROM memory.line_sources s WHERE s.line_id = b.line_id)
                    OR EXISTS (SELECT FROM memory.line_channel_sources s WHERE s.line_id = b.line_id))
        )
    ) THEN
        RETURN;
    END IF;
    WITH ended AS (
        UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'forge_revert', contested_with = NULL
        WHERE page_slug = page_key AND agent_id = '*' AND NOT in_file AND grade <> 'owner'
            AND NOT line_id = ANY(target.lines)
            AND NOT line_id = ANY(target.contested_left)
            AND NOT line_id = ANY(target.contested_right)
            AND ((state IN ('current', 'contested')
                    AND (line_id = ANY(prior) OR line_id = ANY(target.hidden)))
                OR (state = 'contested' AND contested_with = ANY(target.lines)))
        RETURNING line_id
    ) INSERT INTO memory.line_events (line_id, kind, reason) SELECT line_id, 'ended', 'forge_revert' FROM ended;
    UPDATE memory.lines SET state = 'current', contested_with = NULL
    WHERE page_slug = page_key AND state = 'contested'
        AND ((contested_with = ANY(target.lines) AND NOT line_id = ANY(target.lines))
            OR (contested_with = ANY(target.contested_left || target.contested_right)
                AND NOT line_id = ANY(target.contested_left || target.contested_right))
            OR (NOT line_id = ANY(target.lines)
                AND NOT line_id = ANY(target.contested_left || target.contested_right)
                AND EXISTS (SELECT FROM memory.lines partner
                    WHERE partner.line_id = memory.lines.contested_with AND partner.state <> 'contested')));
    WITH restored AS (
        UPDATE memory.lines SET state = 'current', ended_at = NULL, end_reason = NULL, replaced_by = NULL,
            contested_with = NULL
        WHERE page_slug = page_key AND agent_id = '*' AND NOT in_file AND grade <> 'owner'
            AND line_id = ANY(target.lines) AND state <> 'current'
        RETURNING line_id
    ) INSERT INTO memory.line_events (line_id, kind) SELECT line_id, 'added' FROM restored;
    WITH raw_pairs AS (
        SELECT left_id AS line_id, right_id AS partner, 1 AS prio
        FROM unnest(target.contested_left, target.contested_right) AS p(left_id, right_id)
        UNION ALL
        SELECT right_id AS line_id, left_id AS partner, 2 AS prio
        FROM unnest(target.contested_left, target.contested_right) AS p(left_id, right_id)
    ), pairs AS (
        SELECT DISTINCT ON (line_id) line_id, partner
        FROM raw_pairs
        ORDER BY line_id, prio, partner
    ), contested_restored AS (
        UPDATE memory.lines l
        SET state = 'contested', ended_at = NULL, end_reason = NULL, replaced_by = NULL,
            contested_with = p.partner
        FROM pairs p
        WHERE l.line_id = p.line_id AND l.page_slug = page_key
            AND (l.state <> 'contested' OR l.contested_with IS DISTINCT FROM p.partner)
        RETURNING l.line_id
    ) INSERT INTO memory.line_events (line_id, kind) SELECT line_id, 'contested' FROM contested_restored;
    IF h.compiled AND memory.refinement_can_compile(page) THEN
        PERFORM memory.set_compiled(
            page_key,
            CASE WHEN target.compiled THEN left(body, target.summary_chars) ELSE h.initial_summary END
        );
    END IF;
    UPDATE memory.refinement_heads SET digest = version,
        saved = CASE WHEN h.saved = h.generation THEN generation ELSE h.saved END WHERE page_id = page;
END $function$;
