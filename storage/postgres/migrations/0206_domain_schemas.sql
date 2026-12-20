-- The store takes the names of ARCHITECTURE.md: one schema per domain (talk, goals, memory, world, permissions), and
-- public for the tables several domains share (change notices, the model call ledger, settings, web push; the
-- migration ledger is moved by `lina-core migrate` itself, before it reads it). The schemas brain, channel, roster and
-- vec join memory, reports joins goals, work is divided, and the six old schemas are dropped empty. Nothing cascades:
-- an object this file does not move stops the migration.
--
-- A table keeps its rows, privileges, row-level security, policies, triggers, indexes and constraints through
-- ALTER ... SET SCHEMA. Views, defaults, policies, triggers and BEGIN ATOMIC bodies follow a moved object by
-- themselves. A function whose body is kept as text does not, so each one that names a moved object is written again
-- below with the new names and nothing else changed.

CREATE SCHEMA talk; CREATE SCHEMA goals; CREATE SCHEMA world; CREATE SCHEMA permissions;
GRANT USAGE ON SCHEMA talk, goals, world, permissions TO lina_app;

-- What the first-start script gives memory: tables that left it for talk and world keep getting the same.
ALTER DEFAULT PRIVILEGES IN SCHEMA talk, world GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO lina_app;
ALTER DEFAULT PRIVILEGES IN SCHEMA talk, world GRANT USAGE, SELECT ON SEQUENCES TO lina_app;

-- Out of memory first, so a name freed there can be taken by a table that arrives.
ALTER TABLE memory.agents SET SCHEMA world;
ALTER TABLE memory.call_grants SET SCHEMA permissions;
ALTER TABLE memory.conversations SET SCHEMA talk;
ALTER TABLE memory.events SET SCHEMA public;
ALTER TABLE memory.message_parts SET SCHEMA talk;
ALTER TABLE memory.messages SET SCHEMA talk;
ALTER TABLE memory.model_calls SET SCHEMA public;
ALTER TABLE memory.session_lines SET SCHEMA talk;
ALTER TABLE memory.summaries SET SCHEMA talk;
ALTER TABLE memory.taste_events SET SCHEMA world;
ALTER TABLE memory.taste_evidence SET SCHEMA world;
ALTER TABLE memory.taste_voice_measurements SET SCHEMA world;
ALTER TABLE memory.tastes SET SCHEMA world;
ALTER TABLE memory.tool_calls SET SCHEMA talk;
ALTER TABLE memory.turns SET SCHEMA talk;

-- A table that changes its name takes its indexes and sequences along, so no two names meet in memory.
ALTER INDEX channel.accounts_channel_key_key RENAME TO channel_accounts_channel_key_key;
ALTER INDEX channel.accounts_pkey RENAME TO channel_accounts_pkey;
ALTER INDEX channel.messages_live RENAME TO channel_messages_live;
ALTER INDEX channel.messages_pkey RENAME TO channel_messages_pkey;
ALTER INDEX channel.messages_room_id_key_key RENAME TO channel_messages_room_id_key_key;
ALTER INDEX channel.messages_ts RENAME TO channel_messages_ts;
ALTER INDEX channel.passes_pkey RENAME TO channel_passes_pkey;
ALTER INDEX channel.rooms_account_id_key_key RENAME TO channel_rooms_account_id_key_key;
ALTER INDEX channel.rooms_pkey RENAME TO channel_rooms_pkey;
ALTER INDEX channel.silences_pkey RENAME TO channel_silences_pkey;
ALTER INDEX reports.report_card RENAME TO reports_card;
ALTER INDEX reports.report_desk_path_key RENAME TO reports_desk_path_key;
ALTER INDEX reports.report_goal RENAME TO reports_goal;
ALTER INDEX reports.report_pkey RENAME TO reports_pkey;
ALTER INDEX reports.report_version_pkey RENAME TO report_versions_pkey;
ALTER INDEX roster.answers_pkey RENAME TO link_answers_pkey;
ALTER INDEX roster.joined_pkey RENAME TO people_joined_pkey;
ALTER INDEX roster.links_pkey RENAME TO person_links_pkey;
ALTER INDEX roster.proposals_account_a_account_b_key RENAME TO link_proposals_account_a_account_b_key;
ALTER INDEX roster.proposals_pkey RENAME TO link_proposals_pkey;
ALTER SEQUENCE channel.accounts_account_id_seq RENAME TO channel_accounts_account_id_seq;
ALTER SEQUENCE channel.messages_message_id_seq RENAME TO channel_messages_message_id_seq;
ALTER SEQUENCE channel.rooms_room_id_seq RENAME TO channel_rooms_room_id_seq;
ALTER TABLE channel.accounts RENAME TO channel_accounts;
ALTER TABLE channel.messages RENAME TO channel_messages;
ALTER TABLE channel.passes RENAME TO channel_passes;
ALTER TABLE channel.rooms RENAME TO channel_rooms;
ALTER TABLE channel.silences RENAME TO channel_silences;
ALTER TABLE reports.report RENAME TO reports;
ALTER TABLE reports.report_version RENAME TO report_versions;
ALTER TABLE roster.answers RENAME TO link_answers;
ALTER TABLE roster.joined RENAME TO people_joined;
ALTER TABLE roster.links RENAME TO person_links;
ALTER TABLE roster.proposals RENAME TO link_proposals;
ALTER VIEW work.agents RENAME TO agent_list;
ALTER VIEW work.reports RENAME TO report_items;
ALTER VIEW work.agent_list SET SCHEMA world;
ALTER VIEW work.goal_stand SET SCHEMA goals;
ALTER VIEW work.items SET SCHEMA goals;
ALTER VIEW work.report_items SET SCHEMA goals;

-- The move.
ALTER TABLE brain.aliases SET SCHEMA memory;
ALTER TABLE brain.extracted SET SCHEMA memory;
ALTER TABLE brain.line_channel_sources SET SCHEMA memory;
ALTER TABLE brain.line_events SET SCHEMA memory;
ALTER TABLE brain.line_sources SET SCHEMA memory;
ALTER TABLE brain.lines SET SCHEMA memory;
ALTER TABLE brain.pages SET SCHEMA memory;
ALTER TABLE channel.channel_accounts SET SCHEMA memory;
ALTER TABLE channel.channel_messages SET SCHEMA memory;
ALTER TABLE channel.channel_passes SET SCHEMA memory;
ALTER TABLE channel.channel_rooms SET SCHEMA memory;
ALTER TABLE channel.channel_silences SET SCHEMA memory;
ALTER TABLE reports.report_versions SET SCHEMA goals;
ALTER TABLE reports.reports SET SCHEMA goals;
ALTER TABLE roster.link_answers SET SCHEMA memory;
ALTER TABLE roster.link_proposals SET SCHEMA memory;
ALTER TABLE roster.people SET SCHEMA memory;
ALTER TABLE roster.people_joined SET SCHEMA memory;
ALTER TABLE roster.person_links SET SCHEMA memory;
ALTER TABLE vec.chunks SET SCHEMA memory;
ALTER TABLE vec.embeddings SET SCHEMA memory;
ALTER TABLE work.area_repos SET SCHEMA goals;
ALTER TABLE work.artifacts SET SCHEMA goals;
ALTER TABLE work.connections SET SCHEMA permissions;
ALTER TABLE work.decisions SET SCHEMA goals;
ALTER TABLE work.fires SET SCHEMA goals;
ALTER TABLE work.goal_titles SET SCHEMA goals;
ALTER TABLE work.goals SET SCHEMA goals;
ALTER TABLE work.machine_asks SET SCHEMA goals;
ALTER TABLE work.machines SET SCHEMA goals;
ALTER TABLE work.notices SET SCHEMA talk;
ALTER TABLE work.pairings SET SCHEMA permissions;
ALTER TABLE work.person SET SCHEMA world;
ALTER TABLE work.push_subscriptions SET SCHEMA public;
ALTER TABLE work.pushes SET SCHEMA public;
ALTER TABLE work.retros SET SCHEMA goals;
ALTER TABLE work.routines SET SCHEMA goals;
ALTER TABLE work.run_notes SET SCHEMA goals;
ALTER TABLE work.runs SET SCHEMA goals;
ALTER TABLE work.secret_uses SET SCHEMA permissions;
ALTER TABLE work.settings SET SCHEMA public;
ALTER TABLE work.tasks SET SCHEMA goals;
ALTER TABLE work.todos SET SCHEMA goals;
ALTER SEQUENCE brain.page_ids SET SCHEMA memory;
ALTER DOMAIN memory.taste_route SET SCHEMA world;
ALTER DOMAIN memory.taste_status SET SCHEMA world;
ALTER DOMAIN memory.taste_strength SET SCHEMA world;
ALTER DOMAIN memory.taste_valence SET SCHEMA world;

-- Functions: renamed in place, then moved.
ALTER FUNCTION channel.extract_next(text) RENAME TO channel_extract_next;
ALTER FUNCTION channel.notices_due(timestamp with time zone) RENAME TO channel_notices_due;
ALTER FUNCTION vec.put(text,bigint,text,vector,text) RENAME TO put_vector;
ALTER FUNCTION brain.add_channel_line(page text, who text, at date, text text, source bigint) SET SCHEMA memory;
ALTER FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[], spans bigint[], use_state text) SET SCHEMA memory;
ALTER FUNCTION brain.all_codes(codes text[], person text) SET SCHEMA memory;
ALTER FUNCTION brain.check_sources(sources bigint[]) SET SCHEMA memory;
ALTER FUNCTION brain.confirm_line(line bigint, by bigint) SET SCHEMA memory;
ALTER FUNCTION brain.confirm_repeated() SET SCHEMA memory;
ALTER FUNCTION brain.contest_lines(line bigint, other bigint, sources bigint[]) SET SCHEMA memory;
ALTER FUNCTION brain.drop_page_vector() SET SCHEMA memory;
ALTER FUNCTION brain.end_line(line bigint, reason text, sources bigint[]) SET SCHEMA memory;
ALTER FUNCTION brain.index(head text, pages jsonb) SET SCHEMA memory;
ALTER FUNCTION brain.line_sources_drop_line() SET SCHEMA memory;
ALTER FUNCTION brain.matching_pages(kind text, name text, codes text[], owner text) SET SCHEMA memory;
ALTER FUNCTION brain.name_key(name text) SET SCHEMA memory;
ALTER FUNCTION brain.page_for(kind text, name text, codes text[], private boolean, make boolean) SET SCHEMA memory;
ALTER FUNCTION brain.pages_one_page() SET SCHEMA memory;
ALTER FUNCTION brain.pages_roster_person() SET SCHEMA memory;
ALTER FUNCTION brain.partner_gone() SET SCHEMA memory;
ALTER FUNCTION brain.person_page(person text, private boolean) SET SCHEMA memory;
ALTER FUNCTION brain.person_said(sources bigint[]) SET SCHEMA memory;
ALTER FUNCTION brain.remember_line(page text, at date, text text, source bigint, replaces bigint, keeps bigint) SET SCHEMA memory;
ALTER FUNCTION brain.set_compiled(page text, text text) SET SCHEMA memory;
ALTER FUNCTION brain.similar_line(page text, who text, text text, other bigint) SET SCHEMA memory;
ALTER FUNCTION brain.stale_compiled(page text) SET SCHEMA memory;
ALTER FUNCTION brain.use_line(line bigint) SET SCHEMA memory;
ALTER FUNCTION brain.write_line(page text, who text, at date, text text, sources bigint[], channel_source bigint, spans bigint[], use_state text, replaces bigint, keeps bigint) SET SCHEMA memory;
ALTER FUNCTION channel.channel_extract_next(zone text) SET SCHEMA memory;
ALTER FUNCTION channel.channel_notices_due(now timestamp with time zone) SET SCHEMA memory;
ALTER FUNCTION memory.cited_uids(native jsonb) SET SCHEMA talk;
ALTER FUNCTION memory.default_source_id(source text, uid text, native jsonb) SET SCHEMA talk;
ALTER FUNCTION memory.grade_of_speaker(speaker text) SET SCHEMA talk;
ALTER FUNCTION memory.messages_drop_summaries() SET SCHEMA talk;
ALTER FUNCTION memory.messages_speaker_by_rule() SET SCHEMA talk;
ALTER FUNCTION memory.messages_trust_grade() SET SCHEMA talk;
ALTER FUNCTION memory.recover_turns() SET SCHEMA talk;
ALTER FUNCTION memory.speaker_by_rule(source text, role text, tool_name text, author text, agent_id text, native jsonb, OUT kind text, OUT ref text) SET SCHEMA talk;
ALTER FUNCTION memory.summaries_grade() SET SCHEMA talk;
ALTER FUNCTION memory.taste_check_evidence() SET SCHEMA world;
ALTER FUNCTION memory.taste_keep_history() SET SCHEMA world;
ALTER FUNCTION memory.taste_write() SET SCHEMA world;
ALTER FUNCTION roster.person_of(mark text) SET SCHEMA memory;
ALTER FUNCTION vec.drop_vector() SET SCHEMA memory;
ALTER FUNCTION vec.put_vector(kind text, item_id bigint, model text, embedding vector, digest text) SET SCHEMA memory;
ALTER FUNCTION work.gpu_for(facts jsonb, needs jsonb, free bigint[]) SET SCHEMA goals;
ALTER FUNCTION work.machine_has(facts jsonb, needs jsonb) SET SCHEMA goals;

-- Bodies kept as text, with the new names. A renamed PL/pgSQL function names its parameters by its own name
-- (put.kind), so those follow too.
CREATE OR REPLACE FUNCTION memory.add_channel_line(page text, who text, at date, text text, source bigint)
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
                          '{}', add_channel_line.source, '{}', 'used', NULL, NULL);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                              '{}', add_channel_line.source, '{}', 'used', NULL, written.line_id);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$
;
CREATE OR REPLACE FUNCTION memory.add_line(page text, who text, at date, text text, sources bigint[], spans bigint[] DEFAULT '{}'::bigint[], use_state text DEFAULT 'used'::text)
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
                          add_line.spans, add_line.use_state, NULL, NULL);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                              add_line.spans, add_line.use_state, NULL, written.line_id);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$
;
CREATE OR REPLACE FUNCTION memory.check_sources(sources bigint[])
 RETURNS void
 LANGUAGE plpgsql
 STABLE SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF EXISTS (SELECT 1 FROM unnest(check_sources.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM talk.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $function$
;
CREATE OR REPLACE FUNCTION memory.confirm_line(line bigint, by bigint)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM memory.lines AS l
                   WHERE l.line_id = confirm_line.line AND l.grade = 'external'
                       AND l.agent_id IN ('*', public.lina_current_agent())) THEN
        RAISE EXCEPTION 'line % is not an external line the caller reads', confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT EXISTS (SELECT 1 FROM talk.messages AS m
                   WHERE m.message_id = confirm_line.by AND m.forgotten_at IS NULL
                       AND ((m.agent_id = public.lina_current_agent() AND m.speaker = 'owner' AND m.grade = 'owner')
                            OR (m.source = 'messages' AND m.grade = 'external'
                                AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s
                                                JOIN talk.messages AS source USING (message_id)
                                                WHERE s.line_id = confirm_line.line
                                                    AND source.conversation_id IS NOT DISTINCT FROM m.conversation_id)))) THEN
        RAISE EXCEPTION 'message % does not confirm line %', confirm_line.by, confirm_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.lines SET confirmed_by = confirm_line.by WHERE line_id = confirm_line.line;
    INSERT INTO memory.line_events (line_id, kind, sources)
    VALUES (confirm_line.line, 'confirmed', ARRAY[confirm_line.by]);
END $function$
;
CREATE OR REPLACE FUNCTION memory.confirm_repeated()
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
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
            FROM memory.line_sources AS s
            JOIN memory.lines AS l ON l.line_id = s.line_id
            JOIN talk.messages AS m ON m.message_id = s.message_id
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
            FROM memory.line_sources AS s
            JOIN talk.messages AS m ON m.message_id = s.message_id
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
            UPDATE memory.lines SET confirmed_by = candidate.message_id
            WHERE line_id = candidate.line_id AND confirmed_by IS NULL;
            IF FOUND THEN
                INSERT INTO memory.line_events (line_id, kind, sources)
                VALUES (candidate.line_id, 'confirmed', ARRAY[candidate.message_id]);
            END IF;
            taken := candidate.line_id;
        END IF;
    END LOOP;
END $function$
;
CREATE OR REPLACE FUNCTION memory.contest_lines(line bigint, other bigint, sources bigint[])
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
BEGIN
    PERFORM memory.check_sources(contest_lines.sources);
    PERFORM 1
    FROM memory.lines AS a, memory.lines AS b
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
    UPDATE memory.lines
    SET state = 'contested',
        contested_with = CASE WHEN line_id = contest_lines.line THEN contest_lines.other ELSE contest_lines.line END
    WHERE line_id IN (contest_lines.line, contest_lines.other);
    INSERT INTO memory.line_events (line_id, kind, sources, before)
    SELECT l.line_id, 'contested', contest_lines.sources, left(l.text, 300)
    FROM memory.lines AS l WHERE l.line_id IN (contest_lines.line, contest_lines.other);
END $function$
;
CREATE OR REPLACE FUNCTION memory.drop_page_vector()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    DELETE FROM memory.embeddings WHERE kind = 'page' AND item_id = OLD.page_id;
    RETURN NULL;
END $function$
;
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
    UPDATE memory.lines SET state = 'current', contested_with = NULL WHERE line_id = prior.contested_with;
    INSERT INTO memory.line_events (line_id, kind, reason, sources, before)
    VALUES (prior.line_id, 'ended', end_line.reason, end_line.sources, left(prior.text, 300));
    PERFORM memory.stale_compiled(prior.page_slug);
    RETURN true;
END $function$
;
CREATE OR REPLACE FUNCTION memory.index(head text, pages jsonb)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    -- A page whose file is gone goes with its lines.
    DELETE FROM memory.pages AS p
    WHERE p.path IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements(index.pages) AS f
                        WHERE normalize(f->>'slug', NFC) = p.slug);

    WITH files AS (
        SELECT normalize(f.slug, NFC) AS slug, normalize(f.path, NFC) AS path, f.type,
            normalize(f.title, NFC) AS title, f.compiled, f.sha256,
            nullif(btrim(normalize(f.person, NFC)), '') AS person
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text, person text)
    ), changed AS (
        UPDATE memory.pages AS p
        SET path = files.path, title = files.title, compiled_truth = files.compiled, content_sha256 = files.sha256,
            type = coalesce(files.type, p.type), marked_person = files.person,
            compiled_at = CASE WHEN p.content_sha256 IS DISTINCT FROM files.sha256 THEN now() ELSE p.compiled_at END
        FROM files
        WHERE p.slug = files.slug
            AND (p.content_sha256, p.path, p.title, p.marked_person)
                IS DISTINCT FROM (files.sha256, files.path, files.title, files.person)
    )
    INSERT INTO memory.pages (slug, path, type, title, compiled_truth, content_sha256, marked_person)
    SELECT files.slug, files.path, coalesce(files.type, 'concept'), files.title, files.compiled, files.sha256,
        files.person
    FROM files
    WHERE NOT EXISTS (SELECT 1 FROM memory.pages AS p WHERE p.slug = files.slug);

    -- The files' lines, one for each text of a page (the first one's date and grade), against the rows of the files'
    -- lines. A line with no date keeps the day it was first indexed.
    WITH wanted AS (
        SELECT DISTINCT ON (f.slug, l.line->>'text') f.slug, l.line->>'text' AS text,
            (l.line->>'at')::date AS at, l.line->>'grade' AS grade, f.n, l.n AS m
        FROM (SELECT normalize(e.page->>'slug', NFC) AS slug, e.page->'lines' AS lines, e.n
              FROM jsonb_array_elements(index.pages) WITH ORDINALITY AS e(page, n)) AS f,
            jsonb_array_elements(f.lines) WITH ORDINALITY AS l(line, n)
        ORDER BY f.slug, l.line->>'text', l.n
    ), left_file AS (
        DELETE FROM memory.lines AS b
        WHERE b.in_file
            AND NOT EXISTS (SELECT 1 FROM wanted WHERE wanted.slug = b.page_slug AND wanted.text = b.text)
    ), stayed AS (
        UPDATE memory.lines AS b SET at = coalesce(wanted.at, b.at), grade = wanted.grade
        FROM wanted
        WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text
            AND (b.at, b.grade) IS DISTINCT FROM (coalesce(wanted.at, b.at), wanted.grade)
    )
    INSERT INTO memory.lines (page_slug, at, grade, text, in_file)
    SELECT wanted.slug, coalesce(wanted.at, current_date), wanted.grade, wanted.text, true
    FROM wanted
    WHERE NOT EXISTS (SELECT 1 FROM memory.lines AS b
                      WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text)
    ORDER BY wanted.n, wanted.m;

    -- A source row for each line whose ref names a stored message. Its own statement,
    -- since the lines inserted above are not visible inside theirs.
    INSERT INTO memory.line_sources (line_id, message_id)
    SELECT DISTINCT b.line_id, m.message_id
    FROM jsonb_array_elements(index.pages) AS f
    CROSS JOIN jsonb_array_elements(f->'lines') AS l
    JOIN talk.messages AS m ON m.uid = substr(l->>'ref', 5)
    JOIN memory.lines AS b ON b.page_slug = normalize(f->>'slug', NFC) AND b.in_file AND b.text = l->>'text'
    WHERE l->>'ref' LIKE 'msg:%'
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', index.head)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark;
END $function$
;
CREATE OR REPLACE FUNCTION memory.line_sources_drop_line()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    DELETE FROM memory.lines WHERE line_id = OLD.line_id;
    RETURN NULL;
END $function$
;
CREATE OR REPLACE FUNCTION memory.page_for(kind text, name text, codes text[], private boolean, make boolean)
 RETURNS text
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    owner text := CASE WHEN page_for.private THEN public.lina_current_agent() ELSE '*' END;
    given text[];
    persons text[];
    found text[];
    page text;
    made text;
BEGIN
    IF page_for.name IS NULL OR btrim(page_for.name) = '' THEN
        RAISE EXCEPTION 'a page needs a name' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(coalesce(page_for.codes, '{}')) AS c
               WHERE c IS NULL OR strpos(c, ':') = 0
                   OR btrim(split_part(c, ':', 1)) = '' OR btrim(substr(c, strpos(c, ':') + 1)) = '') THEN
        RAISE EXCEPTION 'a code is scheme:value, with both parts' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT coalesce(array_agg(memory.name_key(c) ORDER BY n), '{}') INTO given
    FROM (SELECT DISTINCT ON (memory.name_key(c)) c, n
          FROM unnest(coalesce(page_for.codes, '{}')) WITH ORDINALITY AS u(c, n)
          ORDER BY memory.name_key(c), n) AS first;
    SELECT coalesce(array_agg(DISTINCT substr(c, strpos(c, ':') + 1)), '{}') INTO persons
    FROM unnest(coalesce(page_for.codes, '{}')) AS c WHERE memory.name_key(split_part(c, ':', 1)) = 'person';
    IF cardinality(persons) > 1 THEN
        RAISE EXCEPTION 'a page has one person' USING ERRCODE = 'invalid_parameter_value';
    END IF;

    -- A lookup that may add a code takes the lock too: two calls with two codes of one scheme could otherwise each
    -- find the same page and give it both.
    IF page_for.make OR cardinality(given) > 0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || page_for.kind || ':' || owner, 0));
    END IF;
    SELECT coalesce(array_agg(m), '{}') INTO found FROM memory.matching_pages(page_for.kind, page_for.name, given, owner) AS m;

    IF cardinality(found) > 1 THEN
        RETURN NULL;
    ELSIF cardinality(found) = 1 THEN
        page := found[1];
        UPDATE memory.pages AS p
        SET codes = p.codes || (SELECT array_agg(g) FROM unnest(given) AS g
                                WHERE g <> ALL (memory.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%')
        WHERE p.slug = page
            AND EXISTS (SELECT 1 FROM unnest(given) AS g
                        WHERE g <> ALL (memory.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%');
        IF owner = '*' THEN
            INSERT INTO memory.aliases (alias_key, slug, alias, origin)
            SELECT memory.name_key(page_for.name), p.slug, page_for.name, 'name'
            FROM memory.pages AS p
            WHERE p.slug = page AND memory.name_key(p.title) <> memory.name_key(page_for.name)
                AND NOT EXISTS (SELECT 1 FROM memory.aliases AS a
                                WHERE a.slug = page AND memory.name_key(a.alias) = memory.name_key(page_for.name))
            ON CONFLICT ON CONSTRAINT aliases_pkey DO NOTHING;
        END IF;
        RETURN page;
    ELSIF NOT page_for.make THEN
        RETURN NULL;
    END IF;

    made := normalize(
        CASE WHEN cardinality(persons) = 1 THEN 'person:' || persons[1]
             ELSE page_for.kind || ':' || page_for.name
                 || coalesce(' (' || (SELECT g FROM unnest(given) AS g WHERE g NOT LIKE 'person:%' LIMIT 1) || ')', '')
        END || CASE WHEN page_for.private THEN '@' || owner ELSE '' END, NFC);
    INSERT INTO memory.pages (slug, agent_id, person, type, title, compiled_truth, codes)
    VALUES (made, owner, persons[1], page_for.kind, page_for.name, '',
            coalesce((SELECT array_agg(g) FROM unnest(given) AS g WHERE g NOT LIKE 'person:%'), '{}'));
    RETURN made;
END $function$
;
CREATE OR REPLACE FUNCTION memory.pages_one_page()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    rows_only boolean := TG_OP = 'INSERT' AND NEW.path IS NULL;
    existing text;
    scheme text;
BEGIN
    IF NOT rows_only AND cardinality(NEW.codes) = 0 THEN
        RETURN NEW;
    END IF;
    NEW.codes := coalesce((SELECT array_agg(DISTINCT memory.name_key(c)) FROM unnest(NEW.codes) AS c), '{}');
    SELECT split_part(c, ':', 1) INTO scheme FROM unnest(memory.all_codes(NEW.codes, NEW.person)) AS c
    GROUP BY 1 HAVING count(*) > 1 LIMIT 1;
    IF scheme IS NOT NULL THEN
        RAISE EXCEPTION 'page % would hold two % codes', NEW.slug, scheme USING ERRCODE = 'check_violation';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || NEW.type || ':' || NEW.agent_id, 0));
    SELECT p.slug INTO existing FROM memory.pages AS p
    WHERE p.type = NEW.type AND p.agent_id = NEW.agent_id AND p.slug <> NEW.slug
        AND memory.all_codes(p.codes, p.person) && memory.all_codes(NEW.codes, NEW.person)
    LIMIT 1;
    IF existing IS NULL AND rows_only THEN
        SELECT m INTO existing
        FROM memory.matching_pages(NEW.type, NEW.title, memory.all_codes(NEW.codes, NEW.person), NEW.agent_id) AS m
        WHERE m <> NEW.slug LIMIT 1;
    END IF;
    IF existing IS NOT NULL THEN
        RAISE EXCEPTION 'a % page already names this: %', NEW.type, existing USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION memory.pages_roster_person()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    NEW.roster_person := memory.person_of(coalesce(NEW.marked_person, NEW.person));
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION memory.set_compiled(page text, text text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    old text;
BEGIN
    SELECT p.compiled_truth INTO old
    FROM memory.pages AS p
    WHERE p.slug = set_compiled.page AND p.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'page % is neither shared nor the caller''s', set_compiled.page
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.pages SET compiled_truth = set_compiled.text, compiled_at = now()
    WHERE slug = set_compiled.page;
    IF old IS DISTINCT FROM set_compiled.text THEN
        INSERT INTO memory.line_events (page_slug, kind, before, after)
        VALUES (set_compiled.page, 'replaced', left(old, 300), left(set_compiled.text, 300));
    END IF;
END $function$
;
CREATE OR REPLACE FUNCTION memory.stale_compiled(page text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    old text;
BEGIN
    SELECT p.compiled_truth INTO old
    FROM memory.pages AS p
    WHERE p.slug = stale_compiled.page AND p.path IS NULL AND p.compiled_truth <> ''
    FOR UPDATE;
    IF FOUND THEN
        UPDATE memory.pages SET compiled_truth = '', compiled_at = now() WHERE slug = stale_compiled.page;
        INSERT INTO memory.line_events (page_slug, kind, before, after)
        VALUES (stale_compiled.page, 'replaced', left(old, 300), '');
        DELETE FROM memory.refine_marks WHERE refiner = 'consolidate' AND subject = stale_compiled.page;
    END IF;
END $function$
;
CREATE OR REPLACE FUNCTION memory.use_line(line bigint)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    UPDATE memory.lines SET use_state = 'used'
    WHERE line_id = use_line.line AND agent_id IN ('*', public.lina_current_agent());
    IF NOT FOUND THEN
        RAISE EXCEPTION 'line % is neither shared nor the caller''s', use_line.line
            USING ERRCODE = 'insufficient_privilege';
    END IF;
END $function$
;
CREATE OR REPLACE FUNCTION memory.write_line(page text, who text, at date, text text, sources bigint[], channel_source bigint, spans bigint[], use_state text, replaces bigint, keeps bigint)
 RETURNS TABLE(outcome text, line_id bigint)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
#variable_conflict use_column
DECLARE
    page_owner text := '*';
    prior memory.lines;
    alike bigint;
    held bigint;
    made bigint;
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

    SELECT l.line_id INTO held
    FROM memory.lines AS l
    WHERE (l.page_slug = write_line.page
           OR (write_line.page IS NULL AND l.page_slug IS NULL AND l.who = write_line.who))
        AND l.state IN ('current', 'contested')
        AND memory.fold(l.text) = memory.fold(write_line.text)
    ORDER BY l.line_id
    LIMIT 1;
    IF held IS NULL AND write_line.keeps IS NULL THEN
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
    ELSE
        INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text, use_state)
        VALUES (page_owner, write_line.page, write_line.who, write_line.at,
                CASE WHEN write_line.channel_source IS NOT NULL OR cardinality(write_line.spans) > 0 THEN 'external'
                     ELSE (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
                           FROM talk.messages AS m WHERE m.message_id = ANY (write_line.sources))
                END,
                write_line.text, write_line.use_state)
        RETURNING line_id INTO made;
        IF write_line.channel_source IS NOT NULL THEN
            INSERT INTO memory.line_channel_sources (line_id, message_id) VALUES (made, write_line.channel_source);
        END IF;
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
        UPDATE memory.lines SET state = 'current', contested_with = NULL WHERE line_id = prior.contested_with;
        INSERT INTO memory.line_events (line_id, kind, sources, channel_source, before)
        VALUES (prior.line_id, 'replaced', write_line.sources, write_line.channel_source, left(prior.text, 300));
        PERFORM memory.stale_compiled(prior.page_slug);
    END IF;
    RETURN QUERY SELECT CASE WHEN held IS NULL THEN 'added' ELSE 'repeated' END, made;
END $function$
;
CREATE OR REPLACE FUNCTION memory.channel_notices_due(now timestamp with time zone)
 RETURNS TABLE(kind text, data jsonb)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    RETURN QUERY
    WITH settings AS (SELECT s.settings FROM public.settings AS s ORDER BY s.rev DESC LIMIT 1),
    on_channels AS (
        SELECT c.key AS channel FROM settings, jsonb_each(coalesce(settings.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    marked AS (
        UPDATE memory.channel_passes AS p SET told = true
        FROM on_channels AS o
        WHERE p.channel = o.channel AND NOT p.told AND p.failed_at > coalesce(p.good_at, '-infinity')
        RETURNING p.channel, p.machine, p.failed_code, p.held_at IS NOT NULL AS held
    )
    SELECT 'channel_failing'::text,
        jsonb_build_object('channel', m.channel, 'machine', m.machine, 'code', m.failed_code, 'held', m.held)
    FROM marked AS m;

    RETURN QUERY
    WITH on_channels AS (
        SELECT c.key AS channel
        FROM (SELECT s.settings FROM public.settings AS s ORDER BY s.rev DESC LIMIT 1) AS newest,
            jsonb_each(coalesce(newest.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    silent AS (
        SELECT o.channel,
            greatest((SELECT max(p.good_at) FROM memory.channel_passes AS p WHERE p.channel = o.channel),
                (SELECT min(r.at) FROM public.settings AS r
                 WHERE r.rev > coalesce((SELECT max(q.rev) FROM public.settings AS q
                                         WHERE q.settings -> 'channels' -> o.channel IS DISTINCT FROM 'true'::jsonb),
                                        0))) AS since
        FROM on_channels AS o
        WHERE NOT EXISTS (SELECT 1 FROM memory.channel_passes AS h WHERE h.channel = o.channel AND h.held_at IS NOT NULL)
    ),
    due AS (
        SELECT s.channel, s.since FROM silent AS s
        WHERE s.since < channel_notices_due.now - interval '1 day'
            AND (SELECT sil.since FROM memory.channel_silences AS sil WHERE sil.channel = s.channel)
                IS DISTINCT FROM s.since
    ),
    told AS (
        INSERT INTO memory.channel_silences AS sil (channel, since) SELECT d.channel, d.since FROM due AS d
        ON CONFLICT (channel) DO UPDATE SET since = EXCLUDED.since
        RETURNING sil.channel, sil.since
    )
    SELECT 'channel_silent'::text,
        jsonb_build_object('channel', t.channel, 'since', extract(epoch FROM t.since)::bigint)
    FROM told AS t;
END $function$
;
CREATE OR REPLACE FUNCTION talk.default_source_id(source text, uid text, native jsonb)
 RETURNS text
 LANGUAGE sql
 IMMUTABLE
AS $function$
    SELECT CASE WHEN source = 'heart'
                THEN coalesce((SELECT string_agg('msg:' || u, ' ') FROM unnest(talk.cited_uids(native)) AS u),
                              'msg:' || uid)
                ELSE 'msg:' || split_part(uid, '#', 1) END $function$
;
CREATE OR REPLACE FUNCTION memory.keep_standing_rule_version()
 RETURNS trigger
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    IF (NEW.rule_id, NEW.version, NEW.kind, NEW.scope, NEW.agent_id, NEW.place_ref, NEW.statement,
        NEW.source_uid, NEW.cites, NEW.said_at, NEW.recorded_by, NEW.filter_match, NEW.grade)
       IS DISTINCT FROM
       (OLD.rule_id, OLD.version, OLD.kind, OLD.scope, OLD.agent_id, OLD.place_ref, OLD.statement,
        OLD.source_uid, OLD.cites, OLD.said_at, OLD.recorded_by, OLD.filter_match, OLD.grade)
       OR (OLD.forgotten_at IS NOT NULL AND OLD.forgotten_at IS DISTINCT FROM NEW.forgotten_at) THEN
        RAISE EXCEPTION 'a recorded standing rule version is immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- The privileged forget path marks forgotten_at, as on talk.messages. Erase all
    -- versions together and keep only the marked row as the tombstone for this ID.
    IF OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL THEN
        PERFORM pg_advisory_xact_lock(hashtextextended(OLD.rule_id::text, 0));
        IF EXISTS (SELECT FROM memory.standing_rules WHERE rule_id = OLD.rule_id AND version > OLD.version) THEN
            RAISE EXCEPTION 'mark the latest standing rule version to forget it' USING ERRCODE = 'check_violation';
        END IF;
        DELETE FROM memory.standing_rules WHERE rule_id = OLD.rule_id AND version <> OLD.version;
        NEW.status := 'forgotten';
        NEW.statement := NULL;
        NEW.source_uid := NULL;
        NEW.cites := '{}';
        NEW.place_ref := NULL;
        NEW.scope := CASE WHEN OLD.agent_id = '*' THEN 'all' ELSE 'agent' END;
        NEW.filter_match := NULL;
        NEW.filtered_count := NULL;
        NEW.replaced_by := NULL;
        NEW.replaced_at := NULL;
    END IF;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION talk.messages_drop_summaries()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    DELETE FROM talk.summaries AS s USING talk.turns AS t
    WHERE t.turn_id = OLD.turn_id AND s.conversation_id = t.conversation_id
        AND t.seq BETWEEN s.from_turn AND s.to_turn;
    UPDATE talk.conversations AS c SET summary = NULL, stale = true
    FROM talk.turns AS t
    WHERE t.turn_id = OLD.turn_id AND c.conversation_id = t.conversation_id AND t.seq <= c.after_turn;
    RETURN NULL;
END $function$
;
CREATE OR REPLACE FUNCTION talk.messages_speaker_by_rule()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    SELECT r.kind, coalesce(NEW.speaker_ref, r.ref) INTO NEW.speaker, NEW.speaker_ref
    FROM talk.speaker_by_rule(NEW.source, NEW.role, NEW.tool_name, NEW.author, NEW.agent_id, NEW.native) AS r;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION talk.messages_trust_grade()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
DECLARE
    rule text;
    cited text[];
    found text[];
    outside boolean;
    asked text := NEW.grade;
BEGIN
    IF NEW.source = 'heart' THEN
        cited := talk.cited_uids(NEW.native);
        IF cardinality(cited) = 0 THEN
            rule := 'agent';
        ELSE
            SELECT array_agg(coalesce(s.grade, 'external')),
                   coalesce(bool_or(s.grade = 'external' AND coalesce(s.speaker, 'unknown') <> 'unknown'), false)
                INTO found, outside
            FROM unnest(cited) AS e(uid) LEFT JOIN talk.messages AS s ON s.uid = e.uid;
            IF outside AND NOT ('owner' = ANY(found) OR 'agent' = ANY(found)) THEN
                RAISE EXCEPTION 'heart row % cites only external items', NEW.uid
                    USING ERRCODE = 'check_violation',
                          HINT = 'Only owner or agent items may change preferences or voice (lina#440).';
            END IF;
            rule := memory.lowest_grade(found);
        END IF;
    ELSIF NEW.role = 'user' AND (NEW.native->>'_compressed_summary') = 'true' THEN
        rule := 'external';
    ELSE
        rule := talk.grade_of_speaker(NEW.speaker);
    END IF;
    IF TG_OP = 'UPDATE' AND asked IS NOT DISTINCT FROM OLD.grade THEN
        -- Not the writer's choice: the speaker or the citations changed. A filled-in speaker decides afresh;
        -- a decided row keeps a grade a writer lowered.
        asked := CASE WHEN coalesce(OLD.speaker, 'unknown') = 'unknown' THEN NULL ELSE OLD.grade END;
    ELSIF TG_OP = 'UPDATE' AND OLD.grade = 'external' THEN
        asked := 'external';
    END IF;
    NEW.grade := CASE WHEN asked IN ('owner', 'agent', 'external')
                      THEN memory.lowest_grade(ARRAY[asked, rule]) ELSE rule END;
    NEW.source_id := coalesce(NEW.source_id, talk.default_source_id(NEW.source, NEW.uid, NEW.native));
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION memory.record_standing_rule(p_rule_id uuid, p_source_uid text, p_kind text, p_scope text, p_agent_id text, p_place_ref text, p_statement text, p_status text DEFAULT 'active'::text, p_cites text[] DEFAULT '{}'::text[], p_filter_match jsonb DEFAULT NULL::jsonb)
 RETURNS integer
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    caller text := public.lina_current_agent();
    recorder text := 'agent:' || caller;
    source_date timestamptz;
    prior memory.standing_rules%ROWTYPE;
    next_version integer;
BEGIN
    SELECT coalesce(m.ts, m.observed_at) INTO source_date FROM talk.messages m
        WHERE m.uid = p_source_uid AND m.source = 'agent' AND m.role = 'user'
          AND m.agent_id = caller AND nullif(m.session_id, '') IS NOT NULL
          AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'standing rule needs an owner turn from a session of the recording agent'
            USING ERRCODE = 'check_violation';
    END IF;
    IF EXISTS (SELECT FROM unnest(p_cites) AS c(uid) WHERE NOT EXISTS (
        SELECT FROM talk.messages m WHERE m.uid = c.uid AND m.agent_id = caller
            AND m.forgotten_at IS NULL AND m.grade <> 'external')) THEN
        RAISE EXCEPTION 'standing rule citation is unavailable or external' USING ERRCODE = 'check_violation';
    END IF;

    -- A row lock alone cannot serialize two first versions, when there is no row yet.
    PERFORM pg_advisory_xact_lock(hashtextextended(p_rule_id::text, 0));
    SELECT * INTO prior FROM memory.standing_rules WHERE rule_id = p_rule_id ORDER BY version DESC LIMIT 1;
    -- The target controls visibility, but the agent that recorded the latest version can also revise it.
    IF FOUND AND prior.agent_id NOT IN ('*', recorder) AND prior.recorded_by <> recorder THEN
        RAISE EXCEPTION 'standing rule unavailable' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_status NOT IN ('active', 'ended') OR prior.status = 'forgotten'
       OR (p_status = 'ended' AND prior.status IS DISTINCT FROM 'active') THEN
        RAISE EXCEPTION 'invalid standing rule transition' USING ERRCODE = 'check_violation';
    END IF;
    next_version := coalesce(prior.version, 0) + 1;
    UPDATE memory.standing_rules SET status = 'replaced', replaced_by = next_version, replaced_at = source_date
        WHERE rule_id = p_rule_id AND status = 'active';
    INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, place_ref, statement,
                                        source_uid, cites, said_at, recorded_by, status, filter_match, filtered_count)
    VALUES (p_rule_id, next_version, p_kind, p_scope, p_agent_id, p_place_ref, p_statement, p_source_uid,
            p_cites, source_date, recorder, p_status, p_filter_match, CASE WHEN p_kind = 'filter' THEN 0 END);
    RETURN next_version;
END $function$
;
CREATE OR REPLACE FUNCTION talk.recover_turns()
 RETURNS void
 LANGUAGE sql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog'
AS $function$
    UPDATE talk.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running');
    WITH unknown AS (
        UPDATE talk.tool_calls SET state = 'unknown' WHERE state = 'staged'
        RETURNING conversation_id, call_id, agent_id, turn_id, tool_name, writes
    ), outcome (content) AS (
        VALUES ('{"code":"outcome_unknown","error":"No result was recorded for this call before its turn ended, so it may or may not have run. It is not run again. Check the current state before you call the tool again."}'::text)
    )
    INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    SELECT 'agent:' || agent_id || ':' || replace(gen_random_uuid()::text, '-', ''), 'agent', agent_id,
           conversation_id::text, conversation_id::text, turn_id, 'tool', 'agent', content,
           encode(sha256(convert_to(content, 'UTF8')), 'hex'), now(), call_id, tool_name
    FROM unknown, outcome WHERE writes AND tool_name IS NOT NULL
    ORDER BY turn_id, call_id $function$
;
CREATE OR REPLACE FUNCTION talk.summaries_grade()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    NEW.grade := (SELECT memory.lowest_grade(array_agg(coalesce(m.grade, 'external')))
                  FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
                  WHERE t.conversation_id = NEW.conversation_id AND t.seq BETWEEN NEW.from_turn AND NEW.to_turn);
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION world.taste_check_evidence()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
DECLARE
    cited text;
    expected_source text;
BEGIN
    -- Lock each source for the transaction so a simultaneous forget cannot slip between
    -- checking the row and recording its citation. A journal is specifically a heart row.
    FOR cited, expected_source IN
        SELECT NEW.journal_uid, 'heart' UNION ALL SELECT unnest(NEW.message_uids), 'agent'
    LOOP
        PERFORM 1 FROM talk.messages
            WHERE uid = cited AND source = expected_source AND agent_id = NEW.agent_id AND forgotten_at IS NULL
              -- Same speaker contract as hermes_cli.heart.evidence.lookup.
              AND (speaker <> 'agent' OR speaker_ref = 'agent:' || agent_id)
              AND (speaker <> 'outside' OR role IS DISTINCT FROM 'user')
            FOR SHARE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'taste evidence requires an available source for this agent' USING ERRCODE = '23514';
        END IF;
    END LOOP;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION world.taste_keep_history()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP <> 'INSERT' THEN
        RAISE EXCEPTION 'taste events are append-only' USING ERRCODE = '23514';
    END IF;
    -- An event needs a parent when written, but outlives a candidate's expiry.
    PERFORM 1 FROM world.tastes WHERE agent_id = NEW.agent_id AND id = NEW.taste_id FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste event requires an existing taste' USING ERRCODE = '23503';
    END IF;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION world.taste_write()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP <> 'INSERT' AND OLD.status = 'forgotten' THEN
        RAISE EXCEPTION 'taste tombstones are immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN
        IF OLD.status = 'candidate' AND OLD.first_seen <= CURRENT_DATE - 14 THEN
            -- Recent evidence still pins the parent through its live-row foreign key.
            DELETE FROM world.taste_evidence WHERE agent_id = OLD.agent_id AND taste_id = OLD.id
                                                AND observed_on <= CURRENT_DATE - 14;
        ELSIF EXISTS (SELECT 1 FROM world.taste_events WHERE agent_id = OLD.agent_id AND taste_id = OLD.id) THEN
            RAISE EXCEPTION 'taste with history can only be deleted at candidate expiry' USING ERRCODE = '23503';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND
        (NEW.agent_id, NEW.id, NEW.target_kind, NEW.first_seen, NEW.label) IS DISTINCT FROM
        (OLD.agent_id, OLD.id, OLD.target_kind, OLD.first_seen, OLD.label) THEN
        RAISE EXCEPTION 'taste identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF NEW.status <> 'forgotten' THEN
        NEW.label_hash := sha256(convert_to(NEW.label, 'UTF8'));
    ELSIF TG_OP = 'UPDATE' THEN
        NEW.label_hash := OLD.label_hash;
        NEW.forgotten_on := CURRENT_DATE;
        NEW.label := NULL;
        NEW.valence := NULL;
        NEW.strength := NULL;
        NEW.origin := NULL;
        NEW.baseline := NULL;
        NEW.protected_passed := NULL;
        NEW.protected_at := NULL;
        NEW.protected_rule := NULL;
        DELETE FROM world.taste_evidence WHERE agent_id = OLD.agent_id AND taste_id = OLD.id;
        INSERT INTO world.taste_events (agent_id, taste_id, reason, changed_by, from_status, to_status)
            VALUES (OLD.agent_id, OLD.id, 'forgotten', NEW.forgotten_by, OLD.status, NEW.status);
    END IF;
    RETURN NEW;
END $function$
;
CREATE OR REPLACE FUNCTION memory.drop_vector()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    gone bigint;
BEGIN
    CASE TG_ARGV[0]
        WHEN 'msg' THEN gone := OLD.message_id;
        WHEN 'sum' THEN gone := OLD.summary_id;
        WHEN 'line' THEN gone := OLD.line_id;
    END CASE;
    DELETE FROM memory.embeddings AS e WHERE e.kind = TG_ARGV[0] AND e.item_id = gone;
    RETURN NULL;
END $function$
;
CREATE OR REPLACE FUNCTION memory.put_vector(kind text, item_id bigint, model text, embedding vector, digest text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    row_owner text;
    body text;
BEGIN
    IF put_vector.kind = 'msg' THEN
        SELECT CASE WHEN m.scope = 'agents' THEN '*' ELSE m.agent_id END, m.content INTO row_owner, body
        FROM talk.messages AS m
        WHERE m.message_id = put_vector.item_id AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.role IN ('user', 'assistant') AND m.forgotten_at IS NULL
        FOR SHARE;
    ELSIF put_vector.kind = 'sum' THEN
        SELECT s.agent_id, s.text INTO row_owner, body FROM talk.summaries AS s
        WHERE s.summary_id = put_vector.item_id AND s.agent_id = public.lina_current_agent()
        FOR SHARE;
    ELSIF put_vector.kind = 'line' THEN
        SELECT l.agent_id, l.text INTO row_owner, body FROM memory.lines AS l
        WHERE l.line_id = put_vector.item_id AND l.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    ELSIF put_vector.kind = 'page' THEN
        SELECT p.agent_id, p.title || ' ' || p.compiled_truth INTO row_owner, body FROM memory.pages AS p
        WHERE p.page_id = put_vector.item_id AND p.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    END IF;
    IF row_owner IS NULL THEN
        RAISE EXCEPTION 'no % row % that the caller may read', put_vector.kind, put_vector.item_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF md5(body) IS DISTINCT FROM put_vector.digest THEN
        RETURN;
    END IF;
    INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
    VALUES (put_vector.kind, put_vector.item_id, row_owner, put_vector.model, public.vector_dims(put_vector.embedding), put_vector.embedding)
    ON CONFLICT ON CONSTRAINT embeddings_pkey
    DO UPDATE SET agent_id = excluded.agent_id, dim = excluded.dim, embedding = excluded.embedding;
END $function$
;

-- The agent policy is applied to a table with an agent_id column in any domain schema or in public.
CREATE OR REPLACE FUNCTION public.lina_agent_rls_on_ddl()
 RETURNS event_trigger
 LANGUAGE plpgsql
AS $function$
DECLARE
    obj record;
BEGIN
    FOR obj IN
        SELECT objid FROM pg_event_trigger_ddl_commands()
        WHERE object_type = 'table' AND schema_name IN ('talk', 'goals', 'memory', 'world', 'permissions', 'public')
    LOOP
        IF EXISTS (SELECT 1 FROM pg_attribute
                   WHERE attrelid = obj.objid AND attname = 'agent_id' AND NOT attisdropped) THEN
            PERFORM public.lina_apply_agent_rls(obj.objid::regclass);
        END IF;
    END LOOP;
END $function$
;

-- The old schemas hold nothing now.
DROP SCHEMA brain;
DROP SCHEMA channel;
DROP SCHEMA roster;
DROP SCHEMA vec;
DROP SCHEMA work;
DROP SCHEMA reports;
