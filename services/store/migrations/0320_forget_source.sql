-- Forgetting a source, memory line, span, rule, channel message, or Brain page (lina#95).
-- Records an opaque forget ledger without copying deleted content, blocks recreation by retries,
-- later intake, concurrent writes, delayed refinements, or repository restores, and cascades
-- forgetting to summaries, session lines, compiled pages, Brain refinement heads, and decisions.
-- Rollback: DROP TRIGGER messages_prevent_forgotten_reinsert ON talk.messages;
--     DROP TRIGGER messages_forgotten_cascade ON talk.messages;
--     DROP TRIGGER withdraw_source_evidence ON memory.sources;
--     DROP TRIGGER withdraw_reviews ON learning.evidence;
--     DROP TRIGGER withdraw_goal_reads ON memory.reads;
--     DROP FUNCTION learning.withdraw_goal_reads();
--     DROP TRIGGER skip_withdrawn_goal ON learning.evidence;
--     DROP FUNCTION learning.skip_withdrawn_goal();
--     DROP TABLE learning.withdrawn_goals;
--     DROP TRIGGER link_extracted_fact ON learning.evidence;
--     DROP FUNCTION learning.link_extracted_fact(), learning.extracted_line(text, text, text);
--     ALTER TABLE learning.evidence DROP COLUMN line_id;
--     DROP FUNCTION learning.withdraw_source_evidence(), learning.withdraw_reviews(),
--         memory.clear_compiled_history(text, bigint), memory.masked_extraction(bigint, text);
--     DROP TRIGGER line_sources_prevent_forgotten ON memory.line_sources;
--     DROP TRIGGER channel_messages_prevent_forgotten_reinsert ON memory.channel_messages;
--     DROP FUNCTION memory.forget_order_context(uuid),
--         memory.enqueue_repo_purge(text, bigint, text, boolean, text),
--         memory.list_pending_repo_purges(), memory.complete_repo_purge(bigint),
--         memory.forget_line(bigint, bigint, text, text),
--         memory.forget_message(text, bigint, text), memory.forget_source(bigint, bigint, text),
--         memory.forget_span(bigint, bigint, text), memory.forget_page(text, boolean, bigint, text),
--         memory.forget_rule(uuid, bigint, text), memory.forget_channel(bigint, bigint, text),
--         memory.messages_forgotten_cascade(), memory.messages_prevent_forgotten_reinsert(),
--         memory.line_sources_prevent_forgotten(), memory.channel_messages_prevent_forgotten_reinsert(),
--         memory.clear_compiled_forgotten(text), memory.lock_compilation_page(text),
--         memory.store_summary(uuid, integer, bigint, bigint, text[], text);
--     recreate talk.messages_drop_summaries() and memory.index(text, jsonb) as in 0206_domain_schemas.sql,
--         and memory.add_span(bigint, integer, integer) as in 0195_spans.sql;
--     DROP FUNCTION memory.extraction_page(text, text, text, bigint);
--     DROP FUNCTION memory.lock_extraction_message(text, bigint, uuid);
--     REVOKE EXECUTE ON FUNCTION memory.name_key(text) FROM lina_app;
--     DROP TABLE memory.pending_repo_purges, memory.forgotten.

CREATE TABLE memory.forgotten (
    forget_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('msg', 'line', 'source', 'span', 'page', 'page_history', 'refinement', 'rule', 'chan')),
    target_key text NOT NULL,
    source_message_id bigint,
    page_id bigint,
    page_slug text,
    page_path text,
    page_names bytea[],
    page_source_through bigint,
    page_message_through bigint,
    page_channel_through bigint,
    span_source_id bigint,
    span_start integer,
    span_end integer,
    channel_room_id bigint,
    channel_key text,
    content_sha256 text,
    agent_id text NOT NULL,
    person_ref text NOT NULL,
    order_message_id bigint NOT NULL REFERENCES talk.messages (message_id) ON DELETE RESTRICT,
    reason text NOT NULL DEFAULT 'forgotten' CHECK (reason = 'forgotten'),
    forgotten_at timestamptz NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX forgotten_unique_entry
    ON memory.forgotten (kind, target_key, coalesce(source_message_id, -1), coalesce(content_sha256, ''),
        (CASE WHEN kind IN ('page', 'page_history') THEN page_id ELSE 0 END));
CREATE INDEX forgotten_page_names ON memory.forgotten USING gin (page_names) WHERE page_names IS NOT NULL;
CREATE INDEX forgotten_kind_key ON memory.forgotten (kind, target_key);
CREATE INDEX forgotten_source_hash ON memory.forgotten (source_message_id, content_sha256)
    WHERE kind = 'line' AND content_sha256 IS NOT NULL;
CREATE INDEX forgotten_span_range ON memory.forgotten (span_source_id, span_start, span_end)
    WHERE kind = 'span' AND span_source_id IS NOT NULL;
CREATE INDEX forgotten_channel_identity ON memory.forgotten (channel_room_id, channel_key)
    WHERE kind = 'chan' AND channel_room_id IS NOT NULL;

CREATE POLICY lina_shared_rows ON memory.forgotten FOR SELECT TO lina_app USING (agent_id = '*');
REVOKE ALL ON memory.forgotten FROM lina_app;
GRANT SELECT ON memory.forgotten TO lina_app;

CREATE FUNCTION memory.lock_compilation_page(page text) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM FROM memory.pages AS p
    WHERE p.slug = lock_compilation_page.page AND p.path IS NULL
        AND p.agent_id IN ('*', public.lina_current_agent())
    FOR NO KEY UPDATE;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION memory.lock_compilation_page(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.lock_compilation_page(text) TO lina_app;

CREATE FUNCTION memory.clear_compiled_forgotten(page text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_page bigint;
BEGIN
    SELECT page_id INTO target_page FROM memory.pages
    WHERE slug = clear_compiled_forgotten.page AND path IS NULL FOR NO KEY UPDATE;
    UPDATE memory.pages
    SET compiled_truth = '', compiled_at = now()
    WHERE slug = clear_compiled_forgotten.page AND path IS NULL AND compiled_truth <> '';
    IF FOUND THEN
        INSERT INTO memory.line_events (page_slug, kind)
        VALUES (clear_compiled_forgotten.page, 'forgotten');
    END IF;
    -- The page update can capture the old summary as the baseline for a file deletion.
    UPDATE memory.refinement_heads SET initial_summary = '' WHERE page_id = target_page AND initial_summary <> '';
    UPDATE memory.refinement_versions SET summary_chars = 0 WHERE page_id = target_page AND summary_chars <> 0;
    DELETE FROM memory.refine_marks
    WHERE refiner = 'consolidate' AND subject = clear_compiled_forgotten.page;
END $$;
REVOKE ALL ON FUNCTION memory.clear_compiled_forgotten(text) FROM PUBLIC;

CREATE FUNCTION memory.store_summary(conv uuid, level_no integer, first_seq bigint, last_seq bigint,
    sources text[], result_text text) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    revisions text[];
BEGIN
    PERFORM FROM talk.conversations WHERE conversation_id = conv FOR NO KEY UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF level_no = 0 THEN
        revisions := ARRAY(
            SELECT m.message_id::text || ':' || m.xmin::text
            FROM talk.turns t JOIN talk.messages m USING (turn_id)
            WHERE t.conversation_id = conv AND t.seq BETWEEN first_seq AND last_seq AND m.forgotten_at IS NULL
            ORDER BY t.seq, m.message_id
        );
    ELSE
        revisions := ARRAY(
            SELECT s.summary_id::text || ':' || s.xmin::text FROM talk.summaries s
            WHERE s.conversation_id = conv AND s.depth = level_no - 1
                AND s.from_turn >= first_seq AND s.to_turn <= last_seq
            ORDER BY s.from_turn
        );
    END IF;
    IF revisions = sources THEN
        INSERT INTO talk.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        VALUES (public.lina_current_agent(), conv, level_no, first_seq, last_seq, result_text)
        ON CONFLICT DO NOTHING;
    END IF;
END $$;
REVOKE ALL ON FUNCTION memory.store_summary(uuid, integer, bigint, bigint, text[], text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.store_summary(uuid, integer, bigint, bigint, text[], text) TO lina_app;

-- Any deleted message marks its conversation stale so session_lines cannot replay withdrawn text.
CREATE OR REPLACE FUNCTION talk.messages_drop_summaries() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE talk.conversations AS c
    SET summary = CASE WHEN c.after_turn IS NOT NULL AND t.seq <= c.after_turn THEN NULL ELSE c.summary END,
        stale = true
    FROM talk.turns AS t
    WHERE t.turn_id = OLD.turn_id AND c.conversation_id = t.conversation_id;
    DELETE FROM talk.summaries AS s USING talk.turns AS t
    WHERE t.turn_id = OLD.turn_id AND s.conversation_id = t.conversation_id
        AND t.seq BETWEEN s.from_turn AND s.to_turn;
    RETURN NULL;
END $$;

-- Marking a message forgotten cascades to summaries, conversation staleness, compiled pages,
-- Brain refinement heads (lina#762), extraction jobs, and decision grounds without copying text.
CREATE FUNCTION memory.messages_forgotten_cascade() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    affected_slug text;
    first_event bigint;
BEGIN
    IF NEW.turn_id IS NOT NULL THEN
        UPDATE talk.conversations AS c
        SET summary = CASE WHEN c.after_turn IS NOT NULL AND t.seq <= c.after_turn THEN NULL ELSE c.summary END,
            stale = CASE WHEN c.after_turn IS NOT NULL AND t.seq <= c.after_turn THEN true ELSE c.stale END
        FROM talk.turns AS t
        WHERE t.turn_id = NEW.turn_id AND c.conversation_id = t.conversation_id;
        DELETE FROM talk.summaries AS s USING talk.turns AS t
        WHERE t.turn_id = NEW.turn_id AND s.conversation_id = t.conversation_id
            AND t.seq BETWEEN s.from_turn AND s.to_turn;
    END IF;

    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.line_sources AS s
        JOIN memory.lines AS l USING (line_id)
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE s.message_id = NEW.message_id
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    DELETE FROM learning.evidence e WHERE e.kind = 'page_change' AND (
        starts_with(e.event_key, 'extract:kept:' || NEW.message_id || ':')
        OR EXISTS (SELECT FROM memory.line_sources ls WHERE ls.message_id = NEW.message_id AND ls.line_id = e.line_id)
    );

    UPDATE memory.refinement_heads AS h
    SET generation = h.generation + 1
    WHERE EXISTS (
        SELECT 1 FROM memory.pages AS p
        JOIN memory.lines AS l ON l.page_slug = p.slug
        JOIN memory.line_sources AS s ON s.line_id = l.line_id
        WHERE p.page_id = h.page_id AND p.agent_id = '*' AND s.message_id = NEW.message_id
    );

    UPDATE memory.extraction_jobs
    SET outcome = 'withdrawn', claim = NULL
    WHERE outcome IS NULL AND (
        (kind = 'kept' AND item = NEW.message_id)
        OR (kind = 'source' AND item IN (
            SELECT src.source_id FROM memory.sources AS src WHERE src.message_id = NEW.message_id
        ))
    );

    INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence)
    SELECT d.agent_id, 'withdrawn', 'the grounds of decision ' || d.decision_id,
        'left it out of later judgments: a source it rests on is forgotten',
        jsonb_build_object('decision', d.decision_id,
            'gone', jsonb_build_object('kind', 'message', 'id', NEW.message_id))
    FROM permissions.decisions AS d
    WHERE d.evidence ? 'sources'
        AND d.evidence -> 'sources' @> jsonb_build_array(jsonb_build_object('kind', 'message', 'id', NEW.message_id))
        AND NOT EXISTS (
            SELECT 1 FROM permissions.decisions AS w
            WHERE w.kind = 'withdrawn'
                AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
                AND w.evidence -> 'gone' = jsonb_build_object('kind', 'message', 'id', NEW.message_id)
        )
    ORDER BY d.decision_id;

    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.messages_forgotten_cascade() FROM PUBLIC;
CREATE TRIGGER messages_forgotten_cascade AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION memory.messages_forgotten_cascade();

-- Block re-inserting a message whose uid was forgotten (e.g. via retry or later intake).
CREATE FUNCTION memory.messages_prevent_forgotten_reinsert() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM memory.forgotten AS f
        WHERE f.kind = 'msg'
            AND (f.target_key = NEW.uid OR f.target_key = split_part(NEW.uid, '#', 1))
    ) THEN
        RAISE EXCEPTION 'message % was forgotten and cannot be recreated', NEW.uid
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.messages_prevent_forgotten_reinsert() FROM PUBLIC;
CREATE TRIGGER messages_prevent_forgotten_reinsert BEFORE INSERT ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION memory.messages_prevent_forgotten_reinsert();

-- Block attaching a forgotten message or recreating a forgotten line from the same source.
-- A separate later statement has a distinct message_id and is allowed.
CREATE FUNCTION memory.line_sources_prevent_forgotten() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    msg_forgotten boolean;
    line_row record;
    text_hash text;
BEGIN
    SELECT m.forgotten_at IS NOT NULL INTO msg_forgotten
    FROM talk.messages AS m WHERE m.message_id = NEW.message_id;
    IF coalesce(msg_forgotten, false) THEN
        RAISE EXCEPTION 'source message % is forgotten', NEW.message_id
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT l.page_slug, l.who, l.text INTO line_row
    FROM memory.lines AS l WHERE l.line_id = NEW.line_id;
    IF FOUND THEN
        text_hash := encode(sha256(convert_to(memory.fold(line_row.text), 'UTF8')), 'hex');
        IF EXISTS (
            SELECT 1 FROM memory.forgotten AS f
            WHERE f.kind = 'line'
                AND f.source_message_id = NEW.message_id
                AND f.content_sha256 = text_hash
        ) THEN
            RAISE EXCEPTION 'line was forgotten for source message %', NEW.message_id
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.line_sources_prevent_forgotten() FROM PUBLIC;
CREATE TRIGGER line_sources_prevent_forgotten BEFORE INSERT ON memory.line_sources
    FOR EACH ROW EXECUTE FUNCTION memory.line_sources_prevent_forgotten();

-- Indexing a Brain repository snapshot skips pages and lines recorded in memory.forgotten so
-- restoring or indexing a prior version cannot recreate deleted items.
CREATE OR REPLACE FUNCTION memory.index(head text, pages jsonb)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    DELETE FROM memory.pages AS p
    WHERE p.path IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM jsonb_array_elements(index.pages) AS f
            WHERE normalize(f->>'slug', NFC) = p.slug
                AND NOT EXISTS (
                    SELECT 1 FROM memory.forgotten AS fg
                    WHERE fg.kind IN ('page', 'page_history')
                        AND (fg.target_key = normalize(f->>'path', NFC)
                             OR fg.target_key = normalize(f->>'slug', NFC))
                        AND (fg.kind = 'page_history'
                             OR fg.content_sha256 IS NULL
                             OR fg.content_sha256 = f->>'sha256')
                )
        );

    WITH raw_files AS (
        SELECT normalize(f.slug, NFC) AS slug, normalize(f.path, NFC) AS path, f.type,
            normalize(f.title, NFC) AS title, f.compiled, f.sha256,
            nullif(btrim(normalize(f.person, NFC)), '') AS person
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text, person text)
    ), files AS (
        SELECT rf.* FROM raw_files AS rf
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind IN ('page', 'page_history')
                AND (fg.target_key = rf.path OR fg.target_key = rf.slug)
                AND (fg.kind = 'page_history'
                     OR fg.content_sha256 IS NULL
                     OR fg.content_sha256 = rf.sha256)
        )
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

    WITH allowed_pages AS (
        SELECT normalize(e.page->>'slug', NFC) AS slug,
            normalize(e.page->>'path', NFC) AS path,
            e.page->>'sha256' AS sha256,
            e.page->'lines' AS lines, e.n
        FROM jsonb_array_elements(index.pages) WITH ORDINALITY AS e(page, n)
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind IN ('page', 'page_history')
                AND (fg.target_key = normalize(e.page->>'path', NFC)
                     OR fg.target_key = normalize(e.page->>'slug', NFC))
                AND (fg.kind = 'page_history'
                     OR fg.content_sha256 IS NULL
                     OR fg.content_sha256 = e.page->>'sha256')
        )
    ), wanted AS (
        SELECT DISTINCT ON (f.slug, l.line->>'text') f.slug, l.line->>'text' AS text,
            (l.line->>'at')::date AS at, l.line->>'grade' AS grade, f.n, l.n AS m
        FROM allowed_pages AS f,
            jsonb_array_elements(f.lines) WITH ORDINALITY AS l(line, n)
        WHERE NOT EXISTS (
            SELECT 1 FROM memory.forgotten AS fg
            WHERE fg.kind = 'line'
                AND fg.source_message_id IS NULL
                AND fg.page_slug = f.slug
                AND fg.content_sha256 = encode(sha256(convert_to(memory.fold(l.line->>'text'), 'UTF8')), 'hex')
        )
        AND NOT (
            l.line->>'ref' LIKE 'msg:%'
            AND (
                EXISTS (
                    SELECT 1 FROM talk.messages AS m
                    WHERE m.uid = substr(l.line->>'ref', 5) AND m.forgotten_at IS NOT NULL
                )
                OR EXISTS (
                    SELECT 1 FROM memory.forgotten AS fg
                    WHERE fg.kind = 'msg' AND fg.target_key = substr(l.line->>'ref', 5)
                )
                OR EXISTS (
                    SELECT 1 FROM talk.messages AS m
                    JOIN memory.forgotten AS fg
                        ON fg.kind = 'line'
                        AND fg.source_message_id = m.message_id
                        AND fg.content_sha256 = encode(sha256(convert_to(memory.fold(l.line->>'text'), 'UTF8')), 'hex')
                    WHERE m.uid = substr(l.line->>'ref', 5)
                )
            )
        )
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

    INSERT INTO memory.line_sources (line_id, message_id)
    SELECT DISTINCT b.line_id, m.message_id
    FROM jsonb_array_elements(index.pages) AS f
    CROSS JOIN jsonb_array_elements(f->'lines') AS l
    JOIN talk.messages AS m ON m.uid = substr(l->>'ref', 5) AND m.forgotten_at IS NULL
    JOIN memory.lines AS b ON b.page_slug = normalize(f->>'slug', NFC) AND b.in_file AND b.text = l->>'text'
    WHERE l->>'ref' LIKE 'msg:%'
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', index.head)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark;
END $function$;

-- Core-supplied ordering message for a running turn. Callers cannot substitute another turn, agent, or speaker.
CREATE FUNCTION memory.forget_order_context(turn uuid)
    RETURNS TABLE (
        message_id bigint,
        uid text,
        conversation_id uuid,
        turn_seq bigint,
        turn_state text,
        speaker text,
        person_ref text,
        content text,
        has_own_text boolean,
        prev_msg_uid text,
        prev_msg_count integer
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m.message_id,
        m.uid,
        t.conversation_id,
        t.seq,
        t.state,
        m.speaker,
        coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker),
        CASE WHEN m.native ? 'input' THEN coalesce((
            SELECT string_agg(part->>'text', E'\n\n' ORDER BY n)
            FROM jsonb_array_elements(m.native#>'{input,parts}') WITH ORDINALITY AS parts(part, n)
            WHERE part->>'type' = 'text'
        ), '') ELSE coalesce(m.content, '') END,
        (m.native -> 'input' IS NULL
            OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type == "text")')),
        (SELECT CASE WHEN count(*) = 1 THEN min(pm.uid) END
         FROM talk.turns AS pt
         JOIN talk.messages AS pm ON pm.turn_id = pt.turn_id
         WHERE pt.conversation_id = t.conversation_id
             AND pt.agent_id = public.lina_current_agent()
             AND pt.seq = (
                 SELECT max(pt2.seq) FROM talk.turns AS pt2
                 WHERE pt2.conversation_id = t.conversation_id
                     AND pt2.agent_id = public.lina_current_agent()
                     AND pt2.seq < t.seq
             )
             AND pm.role = 'user'
             AND pm.forgotten_at IS NULL
             AND pm.message_id <> m.message_id),
        (SELECT count(*)::integer
         FROM talk.turns AS pt
         JOIN talk.messages AS pm ON pm.turn_id = pt.turn_id
         WHERE pt.conversation_id = t.conversation_id
             AND pt.agent_id = public.lina_current_agent()
             AND pt.seq = (
                 SELECT max(pt2.seq) FROM talk.turns AS pt2
                 WHERE pt2.conversation_id = t.conversation_id
                     AND pt2.agent_id = public.lina_current_agent()
                     AND pt2.seq < t.seq
             )
             AND pm.role = 'user'
             AND pm.forgotten_at IS NULL
             AND pm.message_id <> m.message_id)
    FROM talk.turns AS t
    JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.turn_id = forget_order_context.turn
        AND t.agent_id = public.lina_current_agent()
        AND m.agent_id = public.lina_current_agent()
        AND m.role = 'user'
        AND m.forgotten_at IS NULL
    ORDER BY m.message_id DESC
    LIMIT 1;
END;
REVOKE ALL ON FUNCTION memory.forget_order_context(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_order_context(uuid) TO lina_app;

-- Helper: validate that order_message is a live owner user message of the current agent and matches actor_person.
CREATE FUNCTION memory.forget_check_order(order_message bigint, actor_person text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT 1
        FROM talk.messages AS m
        JOIN talk.turns AS t ON t.turn_id = m.turn_id
        WHERE m.message_id = forget_check_order.order_message
            AND t.state = 'running'
            AND m.agent_id = public.lina_current_agent()
            AND t.agent_id = public.lina_current_agent()
            AND m.role = 'user'
            AND m.speaker = 'owner'
            AND m.forgotten_at IS NULL
            AND coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) = forget_check_order.actor_person
            AND (m.native -> 'input' IS NULL
                OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type == "text")'))
    );
END;
REVOKE ALL ON FUNCTION memory.forget_check_order(bigint, text) FROM PUBLIC;

-- Forget a single memory line. Leaves its source messages, private conversations, and other lines intact.
CREATE FUNCTION memory.forget_line(target_line bigint, order_message bigint, actor_person text, expected_text text)
    RETURNS TABLE (outcome text, page_slug text, page_path text, in_file boolean, page_id bigint, line_text text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_line record;
    found_page_id bigint;
    found_page_path text;
    text_hash text;
    src_id bigint;
    had_source boolean := false;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT l.* INTO row_line
    FROM memory.lines AS l
    WHERE l.line_id = target_line AND l.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'line' AND target_key = 'line:' || target_line) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        ELSE
            RETURN QUERY SELECT 'missing'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        END IF;
        RETURN;
    END IF;

    -- Recheck person authority: reading a line on a shared agent does not grant delete permission over another person's line.
    IF EXISTS (
        SELECT 1 FROM memory.line_sources AS s
        JOIN talk.messages AS m USING (message_id)
        WHERE s.line_id = row_line.line_id
            AND m.speaker = 'owner'
            AND coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) <> actor_person
    ) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF (expected_text IS NOT NULL AND (row_line.text IS DISTINCT FROM expected_text
            OR row_line.state NOT IN ('current', 'contested')))
        OR (actor_person NOT IN ('owner', 'person:owner') AND (row_line.in_file OR NOT EXISTS (
            SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
            WHERE s.line_id = row_line.line_id AND m.speaker = 'owner'
                AND m.speaker_ref = actor_person
        ))) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    text_hash := encode(sha256(convert_to(memory.fold(row_line.text), 'UTF8')), 'hex');

    FOR src_id IN SELECT DISTINCT s.message_id FROM memory.line_sources AS s WHERE s.line_id = row_line.line_id LOOP
        had_source := true;
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_slug, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('line', 'line:' || row_line.line_id, src_id, row_line.page_slug, text_hash, row_line.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END LOOP;
    IF NOT had_source THEN
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_slug, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('line', 'line:' || row_line.line_id, NULL, row_line.page_slug, text_hash, row_line.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END IF;

    IF row_line.page_slug IS NOT NULL THEN
        SELECT p.page_id, p.path INTO found_page_id, found_page_path FROM memory.pages AS p WHERE p.slug = row_line.page_slug;
    END IF;

    IF row_line.page_slug IS NOT NULL AND row_line.state IN ('current', 'contested') THEN
        PERFORM memory.clear_compiled_history(row_line.page_slug,
            (SELECT min(event_id) FROM memory.line_events WHERE line_id = row_line.line_id));
    END IF;
    DELETE FROM memory.lines WHERE line_id = row_line.line_id;

    IF row_line.page_slug IS NOT NULL THEN
        IF found_page_id IS NOT NULL THEN
            UPDATE memory.refinement_heads SET generation = generation + 1 WHERE memory.refinement_heads.page_id = found_page_id;
        END IF;
    END IF;

    RETURN QUERY SELECT 'forgotten'::text, row_line.page_slug, found_page_path, row_line.in_file, found_page_id,
        CASE WHEN row_line.in_file THEN row_line.text ELSE NULL END;
END $$;
REVOKE ALL ON FUNCTION memory.forget_line(bigint, bigint, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_line(bigint, bigint, text, text) TO lina_app;

-- Forget an explicitly designated message source. Scrubs stored content, cascades dependent lines/sources/spans/reads,
-- marks summaries and session_lines stale, and preserves the requesting order message.
CREATE FUNCTION memory.forget_message(target_uid text, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, conversation_id uuid, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_msg record;
    msg_person text;
    msg_conv uuid;
    pages bigint[];
    hex_id text;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::uuid, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT m.* INTO row_msg
    FROM talk.messages AS m
    WHERE m.uid = target_uid
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'msg' AND target_key = target_uid) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::uuid, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, NULL::uuid, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    -- Never forget the message that requested deletion.
    IF row_msg.message_id = order_message THEN
        RETURN QUERY SELECT 'is_order'::text, NULL::uuid, '{}'::bigint[];
        RETURN;
    END IF;

    -- Reading a cross-agent message (scope = 'agents') does not grant permission to delete another agent's message.
    IF row_msg.agent_id IS DISTINCT FROM public.lina_current_agent() THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::uuid, '{}'::bigint[];
        RETURN;
    END IF;

    msg_person := coalesce(nullif(btrim(row_msg.speaker_ref), ''), row_msg.speaker);
    IF row_msg.speaker = 'owner' THEN
        IF msg_person <> actor_person THEN
            RETURN QUERY SELECT 'unauthorized'::text, NULL::uuid, '{}'::bigint[];
            RETURN;
        END IF;
    ELSIF actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::uuid, '{}'::bigint[];
        RETURN;
    END IF;

    IF row_msg.forgotten_at IS NOT NULL THEN
        RETURN QUERY SELECT 'already_forgotten'::text, NULL::uuid, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT t.conversation_id INTO msg_conv FROM talk.turns AS t WHERE t.turn_id = row_msg.turn_id;

    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.line_sources AS s
    JOIN memory.lines AS l USING (line_id)
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE s.message_id = row_msg.message_id;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('msg', row_msg.uid, NULL, row_msg.content_sha256, row_msg.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE talk.messages
    SET forgotten_at = now(),
        content = '',
        tool_calls = NULL,
        native = '{}'::jsonb,
        content_sha256 = 'forgotten'
    WHERE message_id = row_msg.message_id;

    DELETE FROM talk.message_parts WHERE message_id = row_msg.message_id;
    DELETE FROM memory.sources WHERE message_id = row_msg.message_id;
    DELETE FROM memory.line_sources WHERE message_id = row_msg.message_id;

    -- Scrub session_lines copies of the forgotten message and mark its conversation stale.
    IF msg_conv IS NOT NULL THEN
        UPDATE talk.conversations SET stale = true WHERE conversation_id = msg_conv;
        hex_id := lpad(to_hex(row_msg.message_id), 8, '0');
        IF EXISTS (SELECT 1 FROM talk.turns AS t WHERE t.conversation_id = msg_conv AND t.state = 'running') THEN
            DELETE FROM talk.session_lines AS sl
            WHERE sl.conversation_id = msg_conv
                AND (sl.line LIKE '%"type":"compaction"%'
                     OR sl.line LIKE '%"id":"' || hex_id || '"%'
                     OR sl.line LIKE '%"id":"' || row_msg.uid || '"%');
        ELSE
            DELETE FROM talk.session_lines AS sl WHERE sl.conversation_id = msg_conv;
        END IF;
    END IF;

    RETURN QUERY SELECT 'forgotten'::text, msg_conv, pages;
END $$;
REVOKE ALL ON FUNCTION memory.forget_message(text, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_message(text, bigint, text) TO lina_app;

ALTER TABLE learning.evidence ADD COLUMN line_id bigint REFERENCES memory.lines(line_id) ON DELETE CASCADE;
CREATE INDEX learning_evidence_line ON learning.evidence(line_id) WHERE line_id IS NOT NULL;

-- Older extractions and repeated facts have no returned line id. Match both provenance and fact.
CREATE FUNCTION learning.extracted_line(page text, event text, summary text) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT l.line_id FROM memory.lines l
    WHERE l.page_slug = $1
        AND memory.fold(l.text) = memory.fold(regexp_replace($3, '^.*? \([0-9]{4}-[0-9]{2}-[0-9]{2}\): ', ''))
        AND (EXISTS (
            SELECT FROM memory.line_sources ls LEFT JOIN memory.spans sp USING (span_id)
            WHERE ls.line_id = l.line_id AND $2 = CASE WHEN ls.span_id IS NULL
                THEN 'extract:kept:' || ls.message_id || ':' || $1
                ELSE 'extract:source:' || sp.source_id || ':' || $1 END
        ) OR EXISTS (
            SELECT FROM memory.line_channel_sources cs WHERE cs.line_id = l.line_id
                AND $2 = 'extract:channel:' || cs.message_id || ':' || $1
        ))
    ORDER BY l.line_id DESC LIMIT 1
$$;
REVOKE ALL ON FUNCTION learning.extracted_line(text, text, text) FROM PUBLIC;
CREATE FUNCTION learning.link_extracted_fact() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.line_id IS NULL THEN
        NEW.line_id := learning.extracted_line(NEW.page_slug, NEW.event_key, NEW.summary);
        IF NEW.line_id IS NULL THEN RETURN NULL; END IF;
    END IF;
    IF starts_with(NEW.event_key, 'extract:source:') THEN
        NEW.event_key := NEW.event_key || ':line:' || NEW.line_id;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION learning.link_extracted_fact() FROM PUBLIC;
CREATE TRIGGER link_extracted_fact BEFORE INSERT OR UPDATE OF line_id ON learning.evidence FOR EACH ROW
    WHEN (NEW.kind = 'page_change' AND NEW.page_slug IS NOT NULL AND starts_with(NEW.event_key, 'extract:'))
    EXECUTE FUNCTION learning.link_extracted_fact();
UPDATE learning.evidence SET line_id = learning.extracted_line(page_slug, event_key, summary)
WHERE kind = 'page_change' AND page_slug IS NOT NULL AND starts_with(event_key, 'extract:');

-- Keep review timing for rate limits even when the finding loses its evidence.
CREATE FUNCTION learning.withdraw_reviews() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    withdrawn bigint[];
    reviews uuid[];
BEGIN
    SELECT array_agg(evidence_id), array_agg(shown_in_review_id) INTO withdrawn, reviews
    FROM removed WHERE shown_in_review_id IS NOT NULL;

    UPDATE learning.reviews r
    SET status = 'deferred', reason_code = 'evidence_withdrawn', rationale = '', finding = NULL,
        evidence = coalesce((
            SELECT jsonb_agg(item ORDER BY pos)
            FROM jsonb_array_elements(r.evidence) WITH ORDINALITY AS shown(item, pos)
            WHERE NOT (item->>'evidence_id')::bigint = ANY(withdrawn)
        ), '[]'::jsonb)
    WHERE r.review_id = ANY(reviews);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION learning.withdraw_reviews() FROM PUBLIC;
CREATE TRIGGER withdraw_reviews AFTER DELETE ON learning.evidence
    REFERENCING OLD TABLE AS removed FOR EACH STATEMENT EXECUTE FUNCTION learning.withdraw_reviews();

-- Keep only the goal id when its input disappears before its end summary exists.
CREATE TABLE learning.withdrawn_goals (
    goal_id uuid PRIMARY KEY REFERENCES goals.goals(goal_id) ON DELETE CASCADE
);
REVOKE ALL ON learning.withdrawn_goals FROM PUBLIC, lina_app;

CREATE FUNCTION learning.skip_withdrawn_goal() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT FROM learning.withdrawn_goals w WHERE w.goal_id = NEW.goal_id) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION learning.skip_withdrawn_goal() FROM PUBLIC, lina_app;
CREATE TRIGGER skip_withdrawn_goal BEFORE INSERT ON learning.evidence
    FOR EACH ROW WHEN (NEW.kind = 'goal_end') EXECUTE FUNCTION learning.skip_withdrawn_goal();

-- Goal summaries have no single line. Follow the same turn and run receipts as learning.on_goal_end.
CREATE FUNCTION learning.withdraw_goal_reads() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Serialize with the state update that emits goal_end before removing existing evidence.
    INSERT INTO learning.withdrawn_goals(goal_id)
    SELECT g.goal_id FROM goals.goals g
    WHERE g.state = 'open' AND EXISTS (
        SELECT FROM lost r
        WHERE r.agent_id = g.agent AND (r.span_id IS NOT NULL OR r.line_id IS NOT NULL)
            AND (EXISTS (
                SELECT FROM talk.turns t WHERE t.turn_id = r.turn_id AND t.conversation_id = g.conversation_id
            ) OR EXISTS (
                SELECT FROM goals.runs run JOIN goals.tasks task USING (task_id)
                WHERE run.run_id = r.run_id AND task.goal_id = g.goal_id
            ))
    )
    ORDER BY g.goal_id FOR NO KEY UPDATE OF g
    ON CONFLICT DO NOTHING;

    DELETE FROM learning.evidence e USING lost r
    WHERE e.kind = 'goal_end' AND e.agent_id = r.agent_id
        AND (r.span_id IS NOT NULL OR r.line_id IS NOT NULL)
        AND r.received_at <= e.created_at
        AND (EXISTS (
            SELECT FROM talk.turns t WHERE t.turn_id = r.turn_id AND t.conversation_id::text = e.session_id
        ) OR EXISTS (
            SELECT FROM goals.runs run JOIN goals.tasks task USING (task_id)
            WHERE run.run_id = r.run_id AND task.goal_id = e.goal_id
        ));
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION learning.withdraw_goal_reads() FROM PUBLIC;
CREATE TRIGGER withdraw_goal_reads AFTER DELETE ON memory.reads
    REFERENCING OLD TABLE AS lost FOR EACH STATEMENT EXECUTE FUNCTION learning.withdraw_goal_reads();

-- A source can also disappear when its parent message is forgotten.
CREATE FUNCTION learning.withdraw_source_evidence() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO learning.withdrawn_goals(goal_id)
    SELECT g.goal_id FROM goals.goals g
    WHERE g.state = 'open' AND EXISTS (
        SELECT FROM gone s JOIN talk.turns t USING (turn_id, agent_id)
        WHERE t.conversation_id = g.conversation_id AND s.agent_id = g.agent
    )
    ORDER BY g.goal_id FOR NO KEY UPDATE OF g
    ON CONFLICT DO NOTHING;

    DELETE FROM learning.evidence e USING gone s
    WHERE e.agent_id = s.agent_id AND (
        (e.kind = 'page_change' AND starts_with(e.event_key, 'extract:source:' || s.source_id || ':'))
        OR (e.kind = 'goal_end' AND ('source:' || s.kind || ':' || s.sha256) = ANY(e.sources))
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION learning.withdraw_source_evidence() FROM PUBLIC;
CREATE TRIGGER withdraw_source_evidence AFTER DELETE ON memory.sources
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION learning.withdraw_source_evidence();

CREATE FUNCTION memory.clear_compiled_history(affected_slug text, first_event bigint) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.clear_compiled_forgotten(affected_slug);
    -- The first rewrite after the fact still has the independent, earlier summary on its left.
    WITH rewrites AS (
        SELECT event_id, row_number() OVER (ORDER BY event_id) AS seq
        FROM memory.line_events
        WHERE page_slug = affected_slug AND kind = 'replaced' AND event_id > coalesce(first_event, 0)
    )
    UPDATE memory.line_events e
    SET before = CASE WHEN r.seq = 1 AND first_event IS NOT NULL THEN e.before END, after = NULL
    FROM rewrites r WHERE e.event_id = r.event_id;
END $$;
REVOKE ALL ON FUNCTION memory.clear_compiled_history(text, bigint) FROM PUBLIC;

-- Forget a kept source (memory.sources) and cascade to its spans, citing lines, reads, and decisions.
CREATE FUNCTION memory.forget_source(target_source bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_src record;
    owner_person text;
    pages bigint[];
    affected_slug text;
    first_event bigint;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT s.* INTO row_src
    FROM memory.sources AS s
    WHERE s.source_id = target_source AND s.agent_id = public.lina_current_agent()
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'source' AND target_key = 'source:' || target_source) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) INTO owner_person
    FROM talk.messages AS m WHERE m.message_id = row_src.message_id AND m.speaker = 'owner';
    IF (owner_person IS NOT NULL AND owner_person <> actor_person)
       OR (owner_person IS NULL AND actor_person NOT IN ('owner', 'person:owner')) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.spans AS sp
    JOIN memory.line_sources AS ls ON ls.span_id = sp.span_id
    JOIN memory.lines AS l ON l.line_id = ls.line_id
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE sp.source_id = row_src.source_id;

    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.spans AS sp
        JOIN memory.line_sources AS ls ON ls.span_id = sp.span_id
        JOIN memory.lines AS l ON l.line_id = ls.line_id
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE sp.source_id = row_src.source_id
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('source', 'source:' || row_src.source_id, row_src.message_id, row_src.sha256, row_src.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.extraction_jobs AS ej
    SET outcome = 'withdrawn', claim = NULL
    WHERE ej.kind = 'source' AND ej.item = row_src.source_id AND ej.outcome IS NULL;

    DELETE FROM memory.sources WHERE source_id = row_src.source_id;

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;
REVOKE ALL ON FUNCTION memory.forget_source(bigint, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_source(bigint, bigint, text) TO lina_app;

-- Keep character offsets stable when a later extraction reads the remaining passages.
CREATE FUNCTION memory.masked_extraction(original bigint, body text) RETURNS text
    LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    masked text;
    passage record;
BEGIN
    FOR passage IN SELECT span_start, span_end FROM memory.forgotten
        WHERE kind = 'span' AND span_source_id = original
    LOOP
        masked := overlay(coalesce(masked, body) placing repeat(' ', passage.span_end - passage.span_start)
            from passage.span_start + 1);
    END LOOP;
    RETURN masked;
END $$;
REVOKE ALL ON FUNCTION memory.masked_extraction(bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.masked_extraction(bigint, text) TO lina_app;

-- Forget a kept span (memory.spans) and cascade to lines citing that span without deleting the whole source.
CREATE FUNCTION memory.forget_span(target_span bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_span record;
    owner_person text;
    pages bigint[];
    affected_slug text;
    first_event bigint;
    overlapping_ids bigint[];
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT sp.*, s.message_id INTO row_span
    FROM memory.spans AS sp
    JOIN memory.sources AS s USING (source_id)
    WHERE sp.span_id = target_span AND sp.agent_id = public.lina_current_agent()
    FOR NO KEY UPDATE OF s FOR UPDATE OF sp;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'span' AND target_key = 'span:' || target_span) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) INTO owner_person
    FROM talk.messages AS m WHERE m.message_id = row_span.message_id AND m.speaker = 'owner';
    IF (owner_person IS NOT NULL AND owner_person <> actor_person)
       OR (owner_person IS NULL AND actor_person NOT IN ('owner', 'person:owner')) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT array_agg(sp.span_id) INTO overlapping_ids FROM memory.spans sp
    WHERE sp.source_id = row_span.source_id AND sp.start_char < row_span.end_char AND row_span.start_char < sp.end_char;
    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.line_sources AS ls
    JOIN memory.lines AS l ON l.line_id = ls.line_id
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE ls.span_id = ANY(overlapping_ids);

    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.line_sources AS ls
        JOIN memory.lines AS l ON l.line_id = ls.line_id
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE ls.span_id = ANY(overlapping_ids)
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, span_source_id, span_start, span_end, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('span', 'span:' || row_span.span_id, row_span.message_id, row_span.source_id, row_span.start_char, row_span.end_char, row_span.sha256, row_span.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    DELETE FROM memory.spans WHERE span_id = ANY(overlapping_ids);

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;
REVOKE ALL ON FUNCTION memory.forget_span(bigint, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_span(bigint, bigint, text) TO lina_app;

-- Forget a Brain page (and optionally its repository history).
GRANT EXECUTE ON FUNCTION memory.name_key(text) TO lina_app;

-- No row rejects a stale fact. A NULL slug still allows an unfiled person fact.
CREATE FUNCTION memory.extraction_page(subject_type text, subject_name text, intake text, input_id bigint)
    RETURNS SETOF text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || subject_type || ':*', 0));
    IF EXISTS (
        SELECT FROM memory.forgotten f WHERE f.agent_id = '*'
            AND input_id <= CASE intake WHEN 'source' THEN f.page_source_through
                WHEN 'kept' THEN f.page_message_through WHEN 'channel' THEN f.page_channel_through END
            AND f.page_names @> ARRAY[sha256(convert_to(subject_type || ':' || memory.name_key(subject_name), 'UTF8'))]
    ) THEN
        RETURN;
    END IF;
    RETURN NEXT memory.page_for(subject_type, subject_name, '{}', false, intake = 'source');
END $$;
REVOKE ALL ON FUNCTION memory.extraction_page(text, text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.extraction_page(text, text, text, bigint) TO lina_app;

CREATE FUNCTION memory.forget_page(target_slug text, include_history boolean, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, page_id bigint, page_path text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_page record;
    prev_tomb record;
    ledger_kind text;
    key_name text;
    upgrade_slug text;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    -- Serialize with page_for even when the pending writer would find no page after the delete.
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || p.type || ':*', 0))
    FROM memory.pages p WHERE p.slug = target_slug AND p.agent_id = '*';
    SELECT p.* INTO row_page
    FROM memory.pages AS p
    WHERE p.slug = target_slug AND p.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (
            SELECT 1 FROM memory.forgotten
            WHERE kind = 'page_history' AND (target_key = target_slug OR page_slug = target_slug)
        ) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        SELECT f.* INTO prev_tomb
        FROM memory.forgotten AS f
        WHERE f.kind = 'page' AND (f.target_key = target_slug OR f.page_slug = target_slug)
        ORDER BY f.forget_id DESC
        LIMIT 1;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'missing'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        IF NOT include_history THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        IF (prev_tomb.agent_id = '*' OR prev_tomb.page_path IS NOT NULL)
            AND actor_person NOT IN ('owner', 'person:owner')
        THEN
            RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        upgrade_slug := coalesce(prev_tomb.page_slug, target_slug);
        key_name := coalesce(prev_tomb.page_path, upgrade_slug);

        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('page_history', key_name, NULL, prev_tomb.page_id, upgrade_slug, prev_tomb.page_path, NULL, prev_tomb.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;

        IF prev_tomb.page_path IS NOT NULL AND prev_tomb.page_path <> upgrade_slug THEN
            INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
            VALUES ('page_history', upgrade_slug, NULL, prev_tomb.page_id, upgrade_slug, prev_tomb.page_path, NULL, prev_tomb.agent_id, actor_person, order_message)
            ON CONFLICT DO NOTHING;
        END IF;

        RETURN QUERY SELECT 'forgotten'::text, prev_tomb.page_id, prev_tomb.page_path;
        RETURN;
    END IF;

    IF (row_page.agent_id = '*' OR row_page.path IS NOT NULL) AND actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    ledger_kind := CASE WHEN include_history THEN 'page_history' ELSE 'page' END;
    key_name := coalesce(row_page.path, row_page.slug);

    -- A retry or a backlog can start extracting an old statement long after this delete.
    INSERT INTO memory.forgotten (kind, target_key, page_id, page_slug, page_path, content_sha256, agent_id,
        person_ref, order_message_id, page_names, page_source_through, page_message_through, page_channel_through)
    VALUES (ledger_kind, key_name, row_page.page_id, row_page.slug, row_page.path,
        CASE WHEN include_history THEN NULL ELSE row_page.content_sha256 END,
        row_page.agent_id, actor_person, order_message,
        ARRAY(SELECT sha256(convert_to(row_page.type || ':' || memory.name_key(n), 'UTF8'))
              FROM (SELECT row_page.title AS n UNION SELECT alias FROM memory.aliases WHERE slug = row_page.slug) names),
        (SELECT max(source_id) FROM memory.sources), (SELECT max(message_id) FROM talk.messages),
        (SELECT max(message_id) FROM memory.channel_messages))
    ON CONFLICT DO NOTHING;

    IF row_page.path IS NOT NULL AND row_page.path <> row_page.slug THEN
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
        VALUES (ledger_kind, row_page.slug, NULL, row_page.page_id, row_page.slug, row_page.path,
            CASE WHEN include_history THEN NULL ELSE row_page.content_sha256 END,
            row_page.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END IF;

    WITH removed AS (
        DELETE FROM memory.refinement_versions v WHERE v.page_id = row_page.page_id RETURNING v.digest
    )
    INSERT INTO memory.forgotten (kind, target_key, page_id, content_sha256, agent_id, person_ref, order_message_id)
    SELECT 'refinement', row_page.page_id::text, row_page.page_id, digest, row_page.agent_id, actor_person, order_message
    FROM removed;
    IF FOUND THEN
        -- The same Git head can now contain an owner edit previously reserved for this page.
        DELETE FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*';
    END IF;
    DELETE FROM memory.refine_marks WHERE refiner = 'consolidate' AND subject = row_page.slug;
    DELETE FROM memory.pages WHERE memory.pages.page_id = row_page.page_id;

    RETURN QUERY SELECT 'forgotten'::text, row_page.page_id, row_page.path;
END $$;
REVOKE ALL ON FUNCTION memory.forget_page(text, boolean, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_page(text, boolean, bigint, text) TO lina_app;

-- Forget a standing rule (erases all versions and keeps tombstone via existing trigger).
CREATE FUNCTION memory.forget_rule(target_rule uuid, order_message bigint, actor_person text)
    RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    latest record;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    IF actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN 'unauthorized';
    END IF;

    SELECT r.* INTO latest
    FROM memory.standing_rules AS r
    WHERE r.rule_id = target_rule
        AND (r.agent_id = '*' OR r.agent_id = 'agent:' || public.lina_current_agent())
    ORDER BY r.version DESC
    LIMIT 1
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    IF latest.forgotten_at IS NOT NULL THEN
        RETURN 'already_forgotten';
    END IF;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('rule', target_rule::text, NULL, NULL, latest.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.standing_rules
    SET forgotten_at = now()
    WHERE rule_id = latest.rule_id AND version = latest.version;

    RETURN 'forgotten';
END $$;
REVOKE ALL ON FUNCTION memory.forget_rule(uuid, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_rule(uuid, bigint, text) TO lina_app;

-- Channel rows are not directly readable by the refiner. Lock only the message
-- for its outstanding claim, without exposing any message data.
CREATE FUNCTION memory.lock_extraction_message(job_kind text, target bigint, token uuid)
    RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM memory.extraction_jobs
                   WHERE kind = job_kind AND item = target AND claim = token) THEN
        RETURN;
    END IF;
    IF job_kind = 'kept' THEN
        PERFORM FROM talk.messages WHERE message_id = target AND source = 'messages' FOR SHARE;
    ELSIF job_kind = 'channel' THEN
        PERFORM FROM memory.channel_messages WHERE message_id = target FOR SHARE;
    END IF;
END $$;
REVOKE ALL ON FUNCTION memory.lock_extraction_message(text, bigint, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.lock_extraction_message(text, bigint, uuid) TO lina_app;

-- Forget an external channel message and cascade to dependent lines and decisions.
CREATE FUNCTION memory.forget_channel(target_chan bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_chan record;
    pages bigint[];
    affected_slug text;
    first_event bigint;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;
    IF actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT cm.room_id, cm.key INTO row_chan
    FROM memory.channel_messages AS cm
    WHERE cm.message_id = target_chan
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'chan' AND target_key = 'chan:' || target_chan) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.line_channel_sources AS s
    JOIN memory.lines AS l USING (line_id)
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE s.message_id = target_chan;

    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.line_channel_sources AS s
        JOIN memory.lines AS l USING (line_id)
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE s.message_id = target_chan
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, channel_room_id, channel_key, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('chan', 'chan:' || target_chan, NULL, row_chan.room_id, row_chan.key, NULL, '*', actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.extraction_jobs AS ej
    SET outcome = 'withdrawn', claim = NULL
    WHERE ej.kind = 'channel' AND ej.item = target_chan AND ej.outcome IS NULL;

    -- Shared channel extraction records evidence under the agent that ran it.
    DELETE FROM learning.evidence
    WHERE kind = 'page_change' AND starts_with(event_key, 'extract:channel:' || target_chan || ':');
    DELETE FROM memory.channel_messages WHERE message_id = target_chan;

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;
REVOKE ALL ON FUNCTION memory.forget_channel(bigint, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_channel(bigint, bigint, text) TO lina_app;

-- Pending Brain repository cleanups persisted in the same transaction as DB deletion so failed
-- repository operations are retried without storing deleted content.
CREATE TABLE memory.pending_repo_purges (
    purge_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('page', 'line', 'sync')),
    page_id bigint,
    page_path text,
    include_history boolean NOT NULL DEFAULT false,
    line_digest text,
    agent_id text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
REVOKE ALL ON memory.pending_repo_purges FROM lina_app;

CREATE FUNCTION memory.enqueue_repo_purge(
    p_kind text,
    p_page_id bigint,
    p_page_path text,
    p_include_history boolean,
    p_line_digest text
) RETURNS bigint
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    INSERT INTO memory.pending_repo_purges (kind, page_id, page_path, include_history, line_digest, agent_id)
    VALUES (p_kind, p_page_id, p_page_path, p_include_history, p_line_digest, '*')
    RETURNING purge_id;
END;
REVOKE ALL ON FUNCTION memory.enqueue_repo_purge(text, bigint, text, boolean, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.enqueue_repo_purge(text, bigint, text, boolean, text) TO lina_app;

CREATE FUNCTION memory.list_pending_repo_purges()
    RETURNS TABLE (
        purge_id bigint,
        kind text,
        page_id bigint,
        page_path text,
        include_history boolean,
        line_digest text
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT p.purge_id, p.kind, p.page_id, p.page_path, p.include_history, p.line_digest
    FROM memory.pending_repo_purges AS p
    ORDER BY p.purge_id;
END;
REVOKE ALL ON FUNCTION memory.list_pending_repo_purges() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.list_pending_repo_purges() TO lina_app;

CREATE FUNCTION memory.complete_repo_purge(p_purge_id bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.pending_repo_purges WHERE purge_id = p_purge_id;
END $$;
REVOKE ALL ON FUNCTION memory.complete_repo_purge(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.complete_repo_purge(bigint) TO lina_app;

-- Suppress delayed re-creation of forgotten span ranges without crashing extraction of sibling spans.
CREATE OR REPLACE FUNCTION memory.add_span(source bigint, start_char integer, end_char integer) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    held record;
    made bigint;
BEGIN
    SELECT s.body, s.sha256, s.agent_id INTO held
    FROM memory.sources AS s
    WHERE s.source_id = add_span.source AND s.agent_id = public.lina_current_agent() FOR SHARE;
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
    IF EXISTS (
        SELECT 1 FROM memory.forgotten AS fg
        WHERE fg.kind = 'span'
            AND fg.span_source_id = add_span.source
            AND fg.span_start < add_span.end_char
            AND add_span.start_char < fg.span_end
    ) THEN
        RETURN NULL;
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

-- Suppress redelivery or re-import of a forgotten channel message (room_id, key) without failing the batch.
CREATE FUNCTION memory.channel_messages_prevent_forgotten_reinsert() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM memory.forgotten AS fg
        WHERE fg.kind = 'chan'
            AND fg.channel_room_id = NEW.room_id
            AND fg.channel_key = NEW.key
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.channel_messages_prevent_forgotten_reinsert() FROM PUBLIC;

CREATE TRIGGER channel_messages_prevent_forgotten_reinsert
    BEFORE INSERT ON memory.channel_messages
    FOR EACH ROW EXECUTE FUNCTION memory.channel_messages_prevent_forgotten_reinsert();
