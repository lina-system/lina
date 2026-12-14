-- Channel branch of search, channel message open, and multi-channel conclusion sources (lina#135).
-- lina_app keeps no direct table access to channel or roster tables; every read and write goes through
-- SECURITY DEFINER functions in memory.
-- Rollback: DROP FUNCTION memory.add_channel_line_sources(text, text, date, text, bigint[]),
--   memory.line_channel_refs(bigint), memory.open_channel_message(bigint, integer, integer),
--   memory.search_channels(text[], text, text, integer); DROP INDEX memory.channel_messages_grams;

CREATE INDEX channel_messages_grams ON memory.channel_messages USING gin (memory.grams(text))
    WHERE length(text) <= 20000;

-- Search channel messages by channel, by person, or both, with optional query terms.
-- Messages in left-out rooms are never returned. A confirmed person in memory.people resolves to every
-- linked account across channels; an unlinked name matches at most one account so unlinked accounts are
-- never merged by display name. Matching rows come with more matched terms first, then in time order.
CREATE FUNCTION memory.search_channels(terms text[], by_channel text, by_person text, n integer)
    RETURNS TABLE (ref text, at timestamptz, origin text, excerpt text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH params AS (
        SELECT nullif(btrim(search_channels.by_channel), '') AS ch,
            nullif(btrim(search_channels.by_person), '') AS who,
            coalesce(
                (SELECT array_agg(DISTINCT memory.term(word))
                 FROM unnest(coalesce(search_channels.terms, '{}'::text[])) AS word
                 WHERE memory.term(word) <> ''),
                '{}'::text[]
            ) AS terms
    ),
    direct_people AS (
        SELECT p.person_id
        FROM params CROSS JOIN memory.people AS p
        WHERE params.who IS NOT NULL AND NOT p.owner
            AND (
                (params.who ~ '^roster:[1-9][0-9]{0,17}$' AND p.person_id = substr(params.who, 8)::bigint)
                OR memory.fold(p.name) = memory.fold(params.who)
                OR EXISTS (
                    SELECT 1 FROM memory.person_links AS l
                    JOIN memory.channel_accounts AS a USING (account_id)
                    WHERE l.person_id = p.person_id
                        AND (
                            memory.fold(coalesce(a.name, '')) = memory.fold(params.who)
                            OR a.key = params.who
                            OR (strpos(params.who, ':') > 0
                                AND a.channel = split_part(params.who, ':', 1)
                                AND a.key = substr(params.who, strpos(params.who, ':') + 1))
                        )
                )
                OR EXISTS (
                    SELECT 1 FROM memory.pages AS pg
                    WHERE pg.roster_person = p.person_id
                        AND pg.agent_id IN ('*', public.lina_current_agent())
                        AND (pg.slug = params.who OR memory.fold(pg.title) = memory.fold(params.who))
                )
            )
    ),
    linked_accounts AS (
        SELECT DISTINCT l.account_id
        FROM direct_people AS dp
        JOIN memory.person_links AS l USING (person_id)
    ),
    unlinked_account AS (
        SELECT a.account_id
        FROM params CROSS JOIN memory.channel_accounts AS a
        WHERE params.who IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM linked_accounts)
            AND params.who !~ '^roster:[1-9][0-9]{0,17}$'
            AND a.read_since IS NULL
            AND NOT EXISTS (SELECT 1 FROM memory.person_links AS l WHERE l.account_id = a.account_id)
            AND (params.ch IS NULL OR memory.fold(a.channel) = memory.fold(params.ch))
            AND (
                (strpos(params.who, ':') > 0
                    AND a.channel = split_part(params.who, ':', 1)
                    AND a.key = substr(params.who, strpos(params.who, ':') + 1))
                OR a.key = params.who
                OR memory.fold(coalesce(a.name, '')) = memory.fold(params.who)
            )
        ORDER BY a.account_id
        LIMIT 1
    ),
    person_accounts AS (
        SELECT account_id FROM linked_accounts
        UNION
        SELECT account_id FROM unlinked_account
    ),
    matched AS (
        SELECT m.message_id, m.ts,
            own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
            m.text, 0::bigint AS terms
        FROM params
        CROSS JOIN memory.channel_messages AS m
        JOIN memory.channel_rooms AS r USING (room_id)
        JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
        JOIN memory.channel_accounts AS s ON s.account_id = m.sender
        WHERE cardinality(params.terms) = 0
            AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
            AND NOT r.left_out
            AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
            AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
        UNION ALL
        SELECT found.message_id, found.ts, found.origin, found.text, count(*) AS terms
        FROM params, unnest(params.terms) AS term,
            LATERAL (
                SELECT m.message_id, m.ts,
                    own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
                    m.text
                FROM memory.channel_messages AS m
                JOIN memory.channel_rooms AS r USING (room_id)
                JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
                JOIN memory.channel_accounts AS s ON s.account_id = m.sender
                WHERE memory.grams(m.text) @> memory.grams(term)
                    AND length(m.text) <= 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND NOT r.left_out
                    AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
                    AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
                    AND strpos(memory.fold(m.text), term) > 0
                UNION ALL
                SELECT m.message_id, m.ts,
                    own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key) AS origin,
                    m.text
                FROM memory.channel_messages AS m
                JOIN memory.channel_rooms AS r USING (room_id)
                JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
                JOIN memory.channel_accounts AS s ON s.account_id = m.sender
                WHERE length(m.text) > 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND NOT r.left_out
                    AND (params.ch IS NULL OR memory.fold(own.channel) = memory.fold(params.ch))
                    AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
                    AND strpos(memory.fold(m.text), term) > 0
            ) AS found
        GROUP BY found.message_id, found.ts, found.origin, found.text
    )
    SELECT 'chan:' || matched.message_id, matched.ts, matched.origin,
        memory.excerpt(matched.text, params.terms)
    FROM matched CROSS JOIN params
    ORDER BY matched.terms DESC, matched.ts ASC, matched.message_id ASC
    LIMIT least(greatest(search_channels.n, 1), 50);
END;

-- Paged read of one channel message for `open`, excluding left-out rooms.
CREATE FUNCTION memory.open_channel_message(id bigint, at integer, chars integer)
    RETURNS TABLE (date text, text text, length integer, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT to_char(m.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
        substr(m.text, open_channel_message.at + 1, open_channel_message.chars),
        length(m.text),
        own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key)
    FROM memory.channel_messages AS m
    JOIN memory.channel_rooms AS r USING (room_id)
    JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
    JOIN memory.channel_accounts AS s ON s.account_id = m.sender
    WHERE m.message_id = open_channel_message.id AND NOT r.left_out;
END;

-- Channel source refs (`chan:<id>`) cited by a line the caller can read.
CREATE FUNCTION memory.line_channel_refs(line bigint) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(
        ARRAY(SELECT 'chan:' || s.message_id
              FROM memory.line_channel_sources AS s
              JOIN memory.channel_messages AS m USING (message_id)
              JOIN memory.channel_rooms AS r USING (room_id)
              WHERE s.line_id = line_channel_refs.line AND NOT r.left_out
                  AND EXISTS (SELECT 1 FROM memory.lines AS l
                              WHERE l.line_id = line_channel_refs.line
                                  AND l.agent_id IN ('*', public.lina_current_agent()))
              ORDER BY s.message_id),
        '{}'::text[]);
END;

-- One external line drawn from one or more channel messages. Multiple distinct non-owner senders
-- may be cited together only when they are linked to the same confirmed person in memory.person_links.
CREATE FUNCTION memory.add_channel_line_sources(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    distinct_sources bigint[];
    found_count integer;
    sender_count integer;
    unlinked_count integer;
    person_count integer;
    res record;
BEGIN
    SELECT array_agg(DISTINCT id ORDER BY id) INTO distinct_sources
    FROM unnest(coalesce(add_channel_line_sources.sources, '{}'::bigint[])) AS id
    WHERE id IS NOT NULL;
    IF distinct_sources IS NULL OR cardinality(distinct_sources) = 0 THEN
        RAISE EXCEPTION 'channel line requires at least one channel message'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT count(*),
        count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL),
        count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NULL),
        count(DISTINCT l.person_id) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NOT NULL)
    INTO found_count, sender_count, unlinked_count, person_count
    FROM memory.channel_messages AS m
    JOIN memory.channel_rooms AS r USING (room_id)
    JOIN memory.channel_accounts AS s ON s.account_id = m.sender
    LEFT JOIN memory.person_links AS l ON l.account_id = m.sender
    WHERE m.message_id = ANY (distinct_sources) AND NOT r.left_out;

    IF found_count <> cardinality(distinct_sources) THEN
        RAISE EXCEPTION 'channel message is not readable'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    IF sender_count > 1 AND (unlinked_count > 0 OR person_count <> 1) THEN
        RAISE EXCEPTION 'channel sources belong to unlinked accounts'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    SELECT outcome, line_id INTO res
    FROM memory.write_line(add_channel_line_sources.page, add_channel_line_sources.who, add_channel_line_sources.at,
                           add_channel_line_sources.text, '{}', distinct_sources[1], '{}', 'read', NULL, NULL);
    IF res.outcome = 'added' THEN
        INSERT INTO memory.line_channel_sources (line_id, message_id)
        SELECT res.line_id, id
        FROM unnest(distinct_sources) AS id
        ON CONFLICT DO NOTHING;
        RETURN res.line_id;
    END IF;
    IF res.outcome = 'repeated' AND EXISTS (
        SELECT 1 FROM memory.lines AS l
        WHERE l.line_id = res.line_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.grade = 'external'
    ) THEN
        SELECT count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL),
            count(DISTINCT m.sender) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NULL),
            count(DISTINCT l.person_id) FILTER (WHERE s.read_since IS NULL AND l.person_id IS NOT NULL)
        INTO sender_count, unlinked_count, person_count
        FROM (
            SELECT unnest(distinct_sources) AS message_id
            UNION
            SELECT s.message_id FROM memory.line_channel_sources AS s WHERE s.line_id = res.line_id
        ) AS combined
        JOIN memory.channel_messages AS m USING (message_id)
        JOIN memory.channel_rooms AS r USING (room_id)
        JOIN memory.channel_accounts AS s ON s.account_id = m.sender
        LEFT JOIN memory.person_links AS l ON l.account_id = m.sender
        WHERE NOT r.left_out;

        IF sender_count > 1 AND (unlinked_count > 0 OR person_count <> 1) THEN
            RAISE EXCEPTION 'channel sources belong to unlinked accounts'
                USING ERRCODE = 'insufficient_privilege';
        END IF;

        INSERT INTO memory.line_channel_sources (line_id, message_id)
        SELECT res.line_id, id
        FROM unnest(distinct_sources) AS id
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;

REVOKE ALL ON FUNCTION
    memory.search_channels(text[], text, text, integer),
    memory.open_channel_message(bigint, integer, integer),
    memory.line_channel_refs(bigint),
    memory.add_channel_line_sources(text, text, date, text, bigint[])
    FROM PUBLIC;
GRANT EXECUTE ON FUNCTION
    memory.search_channels(text[], text, text, integer),
    memory.open_channel_message(bigint, integer, integer),
    memory.line_channel_refs(bigint),
    memory.add_channel_line_sources(text, text, date, text, bigint[])
    TO lina_app;
