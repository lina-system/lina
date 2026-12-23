-- An agent proposes an entry of a feed it read, and a refusal follows what the person excluded (lina#816).
-- memory.feed_contributions.entry names the feed entry an item rests on; its identifier, revision and dates are those of
-- memory.source_entries. Existing rows keep every value and name no entry: they rest on a page.
-- memory.feed_contribute gets its body of 0380 again, with parameters for the entry and for what the item is about.
-- talk.web_page_read gets its body of 0380 again and takes the address after a redirect from memory.source_reads, which
-- has one for each address of a call.
-- Rollback, after both functions got their text of 0380 back:
--   DROP FUNCTION memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text, integer,
--       bigint, integer, text[], text[]);
--   DROP FUNCTION memory.feed_coverage(uuid), memory.feed_entries_quoted(bigint, text, integer),
--       memory.source_landed(bigint);
--   DROP INDEX memory.source_reads_feeds;
--   ALTER TABLE memory.feed_contributions DROP COLUMN entry;

ALTER TABLE memory.feed_contributions
    -- NULL: a page, not an entry of a feed.
    ADD COLUMN entry integer,
    ADD CONSTRAINT feed_contributions_entry FOREIGN KEY (source_id, entry)
        REFERENCES memory.source_entries (source_id, n) ON DELETE CASCADE;

-- For the first read of a feed.
CREATE INDEX source_reads_feeds ON memory.source_reads (agent_id, holder, address) WHERE entries_total IS NOT NULL;

-- Where the last `read` that brought *p_source* was after redirects.
CREATE FUNCTION memory.source_landed(p_source bigint) RETURNS text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.final_url
    FROM memory.source_reads AS r
    WHERE r.source_id = p_source AND r.final_url IS NOT NULL
    ORDER BY r.read_id DESC
    LIMIT 1;
$$;

-- As in 0380, and *landed* is also known for a call that read several addresses.
CREATE OR REPLACE FUNCTION talk.web_page_read(p_turn uuid, p_message bigint, p_source bigint)
    RETURNS TABLE (standing boolean, vouched boolean, landed text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(bool_or(m.message_id = p_message), false), coalesce(bool_or(m.tool_name = 'read'), false),
        coalesce(memory.source_landed(p_source),
                 max(m.native #>> '{found,pages,0,url}') FILTER (WHERE m.tool_name = 'read'))
    FROM talk.messages AS m
    WHERE m.turn_id = p_turn AND m.role = 'tool' AND m.forgotten_at IS NULL
        AND (m.message_id = p_message
             OR (m.tool_name = 'read' AND m.native -> 'repeated_sources' @> to_jsonb(p_source)));
$$;

-- The entries of the caller's *p_source* that say *p_passage* in their title or their quoted words; with *p_entry* only
-- that one. What the reader wrote around them, such as "Undated" or "Read more", is no one's statement. *shown* is the
-- title as a heading and the words, each at its place in the source, with blank lines for the rest. *link* is the
-- entry's link if its text shows it: the stored link may hold what the text hides.
CREATE FUNCTION memory.feed_entries_quoted(p_source bigint, p_passage text, p_entry integer)
    RETURNS TABLE (n integer, entry_key text, revision text, published_on date, link text, shown text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.n, e.entry_key, e.revision, e.published_on,
        CASE WHEN strpos(t.body, '](' || e.link || ')') > 0 THEN e.link END,
        repeat(E'\n', e.start_char) || t.heading
            || CASE WHEN t.mark > 0 THEN repeat(E'\n', t.mark - char_length(t.heading)) || '> ' || w.words ELSE '' END
    FROM memory.source_entries AS e
    JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL (SELECT substr(s.body, e.start_char + 1, e.end_char - e.start_char) AS body) AS b
    CROSS JOIN LATERAL (SELECT b.body, split_part(b.body, E'\n', 1) AS heading, strpos(b.body, E'\n> ') AS mark) AS t
    CROSS JOIN LATERAL (SELECT CASE WHEN t.mark > 0 THEN split_part(substr(t.body, t.mark + 3), E'\n', 1) ELSE '' END
                        AS words) AS w
    WHERE e.source_id = p_source AND s.agent_id = public.lina_current_agent()
        AND s.holder = public.lina_current_person()
        AND (p_entry IS NULL OR e.n = p_entry)
        AND (strpos(regexp_replace(t.heading, '^## ', ''), p_passage) > 0 OR strpos(w.words, p_passage) > 0)
    ORDER BY e.n;
$$;

-- As in 0380. In a feed the entry that says the passage is the page (feed_entries_quoted): it supports the item, dates
-- it and, with the feed's site as *p_address*, tells a repeat. *p_first_read* is the agent's first read of the feed for
-- this person. An entry more than *p_new_feed_days* old at that read is refused unless the feed changed it since, and
-- one without a date unless the feed added or changed it since. *p_topics* and *p_sources* are what the item is about
-- and where it comes from, as the core prepares names for memory.feed_excluded.
DROP FUNCTION memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text);
CREATE FUNCTION memory.feed_contribute(
    p_turn uuid,
    p_source bigint,
    p_address text,
    p_passage text,
    p_link text,
    p_title text,
    p_event text,
    p_change text,
    p_event_on date,
    p_summary text,
    p_reason text,
    p_entry integer DEFAULT NULL,
    p_first_read bigint DEFAULT NULL,
    p_new_feed_days integer DEFAULT NULL,
    p_topics text[] DEFAULT NULL,
    p_sources text[] DEFAULT NULL
) RETURNS TABLE (outcome text, contribution_id bigint, detail text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := public.lina_current_person();
    held record;
    page record;
    quoted record;
    first_read memory.source_reads%ROWTYPE;
    v_known_entry boolean;
    v_link text;
    v_at integer;
    v_next integer;
    v_places integer := 1;
    v_span bigint;
    v_key text;
    v_known text[];
    v_said text;
    v_figures text[];
    v_missing text[];
    made record;
BEGIN
    IF v_agent IS NULL OR v_person IS NULL THEN
        RAISE EXCEPTION 'a contribution needs an agent and a person' USING ERRCODE = 'insufficient_privilege';
    END IF;
    -- feed_plain knows every kind of blank, btrim only the space.
    IF char_length(memory.feed_plain(p_passage)) >= 10 IS NOT TRUE
       OR char_length(memory.feed_plain(p_event)) >= 2 IS NOT TRUE
       OR memory.feed_plain(p_title) <> '' IS NOT TRUE
       OR memory.feed_plain(p_summary) <> '' IS NOT TRUE
       OR memory.feed_plain(p_reason) <> '' IS NOT TRUE
       OR char_length(p_passage) > 2000
       OR char_length(btrim(p_title)) > 300
       OR char_length(btrim(p_event)) > 200
       OR char_length(btrim(p_summary)) > 1000
       OR char_length(btrim(p_reason)) > 500
       OR char_length(p_link) > 2000
       OR p_address IS NULL
       OR p_change IN ('announced', 'changed', 'postponed', 'cancelled') IS NOT TRUE THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    -- As memory.feed_publish_check: a change of the person's settings is seen or waits. Taken before the source's lock,
    -- which a forgetting may hold.
    PERFORM FROM memory.feed_settings AS c WHERE c.holder = v_person FOR SHARE;

    -- Every way of forgetting the page locks the source, so this lock is enough. One on its message as well would wait
    -- for a talk.forget_message that waits for the source.
    SELECT s.* INTO held
    FROM memory.sources AS s
    WHERE s.source_id = p_source AND s.turn_id = p_turn AND s.agent_id = v_agent AND s.holder = v_person
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'unknown_source'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    SELECT r.* INTO page FROM talk.web_page_read(held.turn_id, held.message_id, held.source_id) AS r;
    IF held.kind = 'web_page' AND NOT page.standing THEN
        RETURN QUERY SELECT 'source_gone'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF held.kind <> 'web_page' OR NOT page.vouched THEN
        RETURN QUERY SELECT 'not_outside'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF held.body IS NULL THEN
        RETURN QUERY SELECT 'not_held'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF encode(sha256(convert_to(held.body, 'UTF8')), 'hex') <> held.sha256 THEN
        RETURN QUERY SELECT 'source_changed'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF memory.feed_excluded(p_topics, p_sources) THEN
        RETURN QUERY SELECT 'excluded'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT q.*, count(*) OVER () AS places INTO quoted
    FROM memory.feed_entries_quoted(held.source_id, p_passage, p_entry) AS q;
    IF FOUND AND quoted.places = 1 THEN
        -- From here on the entry is the page: another entry supports nothing in it.
        held.body := quoted.shown;
        held.published_on := quoted.published_on;
    ELSIF EXISTS (SELECT FROM memory.source_reads AS r
                  WHERE r.source_id = held.source_id AND r.entries_total IS NOT NULL) THEN
        RETURN QUERY SELECT CASE WHEN quoted.places > 1 THEN 'entry_unclear' ELSE 'not_in_entry' END, NULL::bigint,
            NULL::text;
        RETURN;
    ELSIF p_entry IS NOT NULL THEN
        RETURN QUERY SELECT 'no_entries'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    v_at := strpos(held.body, p_passage);
    IF v_at = 0 THEN
        RETURN QUERY SELECT 'passage_missing'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    v_link := coalesce(p_link, held.origin);
    IF v_link <> held.origin AND v_link IS DISTINCT FROM quoted.link
       AND held.body !~ (regexp_replace(v_link, '([][(){}.*+?^$|\\])', '\\\1', 'g') || '[.,]?(?:$|[]\s<>"'')])') THEN
        RETURN QUERY SELECT 'unsupported_link'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    -- A page may repeat the passage under several headings. Each place reads the page again, so only the first 20 count.
    IF strpos(memory.feed_plain(p_passage), memory.feed_plain(p_event)) = 0 THEN
        WHILE coalesce(strpos(memory.feed_plain(memory.feed_headings(left(held.body, v_at - 1))),
                              memory.feed_plain(p_event)), 0) = 0 LOOP
            v_next := strpos(substr(held.body, v_at + 1), p_passage);
            IF v_next = 0 OR v_places = 20 THEN
                RETURN QUERY SELECT 'unsupported_event'::text, NULL::bigint, NULL::text;
                RETURN;
            END IF;
            v_at := v_at + v_next;
            v_places := v_places + 1;
        END LOOP;
    END IF;

    -- "7 pm" also supports a plain "7".
    v_known := memory.feed_figures(p_passage) || ARRAY(
        SELECT regexp_replace(c.clock, '^0(?=\d)', '')
        FROM regexp_matches(memory.feed_plain(p_passage),
            '(\d{1,2}(?::\d{2})?)\s*[ap]\.?m|오[전후]\s*(\d{1,2}(?::\d{2})?)(?:\s*시\s*(\d{1,2})\s*분)?', 'g') AS h(m)
        CROSS JOIN LATERAL unnest(h.m) AS c(clock)
        WHERE c.clock IS NOT NULL);
    IF p_event_on IS NOT NULL
       AND (('~' || extract(month FROM p_event_on) || '-' || extract(day FROM p_event_on) || '~') <> ALL (v_known)
            OR held.body !~ ('(?:^|\D)' || extract(year FROM p_event_on) || '(?:\D|$)')) THEN
        RETURN QUERY SELECT 'unsupported_event_date'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    v_said := p_title || E'\n' || p_summary;
    v_figures := memory.feed_figures(v_said);
    SELECT array_agg(m.missing ORDER BY m.missing) INTO v_missing
    FROM (
        SELECT CASE WHEN f.figure LIKE '~%-0~' THEN 'month ' || split_part(btrim(f.figure, '~'), '-', 1)
                    ELSE btrim(f.figure, '~') END AS missing
        FROM unnest(v_figures) AS f(figure)
        WHERE f.figure <> ALL (v_known) AND f.figure !~ '^~\d+-0-'
            -- A date of the passage that has no year may get one the page names.
            AND NOT (EXISTS (SELECT FROM unnest(v_figures) AS d(dated)
                             WHERE d.dated ~ ('^~\d+-0-' || f.figure || '~$')
                                 AND '~' || split_part(btrim(d.dated, '~'), '-', 1) || '-0~' = ANY (v_known))
                     AND NOT EXISTS (SELECT FROM unnest(v_known) AS k(dated) WHERE k.dated ~ '^~\d+-0-')
                     AND held.body ~ ('(?:^|\D)' || f.figure || '(?:\D|$)'))
        UNION
        SELECT n.name
        FROM unnest(memory.feed_names(v_said)) AS n(name)
        WHERE strpos(memory.feed_plain(p_passage), n.name) = 0 AND strpos(memory.feed_plain(p_event), n.name) = 0
    ) AS m;
    IF v_missing IS NOT NULL THEN
        RETURN QUERY SELECT 'unsupported_text'::text, NULL::bigint, array_to_string(v_missing, ', ');
        RETURN;
    END IF;

    -- An entry is itself whatever the agent quotes from it or calls its event.
    v_key := encode(sha256(convert_to(CASE WHEN quoted.n IS NULL
        THEN jsonb_build_array(p_address, memory.feed_plain(p_event), memory.feed_plain(p_passage))
        ELSE jsonb_build_array('entry', p_address, quoted.entry_key, quoted.revision) END::text, 'UTF8')), 'hex');
    IF quoted.n IS NOT NULL AND NOT EXISTS (
        SELECT FROM memory.feed_contributions AS f
        WHERE f.agent_id = v_agent AND f.holder = v_person AND f.announcement_key = v_key) THEN
        SELECT r.* INTO first_read
        FROM memory.source_reads AS r
        WHERE r.read_id = p_first_read AND r.agent_id = v_agent AND r.holder = v_person;
        -- Whether the feed held this very entry when the agent first read it. NULL: this turn is the first.
        v_known_entry := CASE WHEN first_read.turn_id <> held.turn_id THEN EXISTS (
            SELECT FROM memory.source_entries AS e
            WHERE e.source_id = first_read.source_id AND e.entry_key = quoted.entry_key
                AND e.revision = quoted.revision) END;
        IF quoted.published_on IS NULL AND v_known_entry IS DISTINCT FROM false THEN
            RETURN QUERY SELECT 'undated_entry'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;
        -- An old entry is news again only when the feed changed it since.
        IF quoted.published_on < (coalesce(first_read.read_at, held.read_at) AT TIME ZONE 'UTC')::date - p_new_feed_days
           AND (v_known_entry IS DISTINCT FROM false
                OR NOT EXISTS (SELECT FROM memory.source_entries AS e
                               WHERE e.source_id = first_read.source_id AND e.entry_key = quoted.entry_key)) THEN
            RETURN QUERY SELECT 'old_entry'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;
    END IF;
    v_span := memory.add_span(held.source_id, v_at - 1, v_at - 1 + char_length(p_passage));
    IF v_span IS NULL THEN
        RETURN QUERY SELECT 'passage_forgotten'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    INSERT INTO memory.feed_contributions AS f (agent_id, holder, turn_id, source_id, span_id, link, title, event, change,
                                                summary, reason, event_on, published_on, read_at, announcement_key, entry)
    VALUES (v_agent, v_person, held.turn_id, held.source_id, v_span, v_link, btrim(p_title), btrim(p_event), p_change,
            btrim(p_summary), btrim(p_reason), p_event_on, held.published_on, held.read_at, v_key, quoted.n)
    ON CONFLICT ON CONSTRAINT feed_contributions_once DO NOTHING
    RETURNING f.contribution_id INTO made;
    IF FOUND THEN
        RETURN QUERY SELECT 'added'::text, made.contribution_id, NULL::text;
        RETURN;
    END IF;
    RETURN QUERY
    SELECT CASE WHEN f.withdrawn_at IS NULL THEN 'repeated' ELSE 'withdrawn' END, f.contribution_id, NULL::text
    FROM memory.feed_contributions AS f
    WHERE f.agent_id = v_agent AND f.holder = v_person AND f.announcement_key = v_key;
END $$;

-- How each web address the `read` tool was given in *p_turn* answered, and how many items the turn added. An agent asks
-- about its own turns, the person outside an agent scope about any of theirs. The core tells partial coverage from no
-- news.
CREATE FUNCTION memory.feed_coverage(p_turn uuid) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'added', (SELECT count(*) FROM memory.feed_contributions AS f
                  WHERE f.turn_id = p_turn AND f.holder = ANY (public.lina_current_holders())
                      AND (public.lina_current_agent() IS NULL OR f.agent_id = public.lina_current_agent())),
        'reads', coalesce(jsonb_agg(
            jsonb_build_object(
                'address', r.address, 'outcome', r.outcome, 'code', r.code, 'http_status', r.http_status,
                'retry_after_s', r.retry_after_s, 'entries_total', r.entries_total,
                'entries_shown', CASE WHEN r.entries_total IS NOT NULL THEN
                    (SELECT count(*) FROM memory.source_entries AS e WHERE e.source_id = r.source_id) END)
            ORDER BY r.read_id), '[]'))
    FROM memory.source_reads AS r
    WHERE r.turn_id = p_turn AND r.holder = ANY (public.lina_current_holders())
        AND (public.lina_current_agent() IS NULL OR r.agent_id = public.lina_current_agent());
$$;

REVOKE ALL ON FUNCTION memory.source_landed(bigint), memory.feed_entries_quoted(bigint, text, integer),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text, integer, bigint, integer,
                           text[], text[]),
    memory.feed_coverage(uuid) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_entries_quoted(bigint, text, integer),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text, integer, bigint, integer,
                           text[], text[]),
    memory.feed_coverage(uuid) TO lina_app;
