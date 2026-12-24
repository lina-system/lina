-- Outside messenger accounts, rooms, messages and poll health belong to the channels domain (lina#1911): their tables and
-- functions leave memory with every row and id. Foreign keys, checks, identity sequences, indexes, triggers and grants
-- follow a table through SET SCHEMA. A body kept as text does not, and no domain reads another's tables, so every
-- function that named a channel table asks a channels function below instead.
--
-- An included room is one the owner did not leave out. Its earlier messages, from before the account was connected,
-- count like later ones (owner's decision of 2026-12-18): evidence no longer asks for `live`, and the extract refiner
-- takes them from a queue of their own, newest first. No stored row is written here, so a data report taken before
-- still matches.
--
-- Rollback: move the tables, indexes, sequences, the reinsert trigger and four functions back to memory under their channel_
-- names; recreate the functions restated below from 0172, 0207, 0281, 0282, 0283, 0292, 0308, 0321, 0347 and 0351; then drop
-- every function made below with CREATE FUNCTION, channels.backfills, channels.collector_names, talk.messages_collected, messages_history,
-- messages_sender and messages.history_read. The names the owner gave the collector's accounts are lost. Imported messages stay; to apply this again, set history_read from
-- memory.extraction_jobs first.

ALTER TABLE memory.channel_accounts SET SCHEMA channels;
ALTER TABLE memory.channel_rooms SET SCHEMA channels;
ALTER TABLE memory.channel_messages SET SCHEMA channels;
ALTER TABLE memory.channel_passes SET SCHEMA channels;
ALTER TABLE memory.channel_silences SET SCHEMA channels;

ALTER TABLE channels.channel_accounts RENAME TO accounts;
ALTER TABLE channels.channel_rooms RENAME TO rooms;
ALTER TABLE channels.channel_messages RENAME TO messages;
ALTER TABLE channels.channel_passes RENAME TO passes;
ALTER TABLE channels.channel_silences RENAME TO silences;
ALTER SEQUENCE channels.channel_accounts_account_id_seq RENAME TO accounts_account_id_seq;
ALTER SEQUENCE channels.channel_rooms_room_id_seq RENAME TO rooms_room_id_seq;
ALTER SEQUENCE channels.channel_messages_message_id_seq RENAME TO messages_message_id_seq;
ALTER INDEX channels.channel_accounts_pkey RENAME TO accounts_pkey;
ALTER INDEX channels.channel_accounts_channel_key_key RENAME TO accounts_channel_key_key;
ALTER INDEX channels.channel_rooms_pkey RENAME TO rooms_pkey;
ALTER INDEX channels.channel_rooms_account_id_key_key RENAME TO rooms_account_id_key_key;
ALTER INDEX channels.channel_messages_pkey RENAME TO messages_pkey;
ALTER INDEX channels.channel_messages_room_id_key_key RENAME TO messages_room_id_key_key;
ALTER INDEX channels.channel_messages_live RENAME TO messages_live;
ALTER INDEX channels.channel_messages_ts RENAME TO messages_ts;
ALTER INDEX channels.channel_messages_grams RENAME TO messages_grams;
ALTER INDEX channels.channel_messages_long RENAME TO messages_long;
ALTER INDEX channels.channel_passes_pkey RENAME TO passes_pkey;
ALTER INDEX channels.channel_silences_pkey RENAME TO silences_pkey;
ALTER TRIGGER channel_messages_prevent_forgotten_reinsert ON channels.messages
    RENAME TO messages_prevent_forgotten_reinsert;

ALTER FUNCTION memory.channel_extract_next(text) SET SCHEMA channels;
ALTER FUNCTION channels.channel_extract_next(text) RENAME TO extract_next;
ALTER FUNCTION memory.channel_notices_due(timestamptz) SET SCHEMA channels;
ALTER FUNCTION channels.channel_notices_due(timestamptz) RENAME TO notices_due;
ALTER FUNCTION memory.add_channel_line(text, text, date, text, bigint, text) SET SCHEMA channels;
ALTER FUNCTION channels.add_channel_line(text, text, date, text, bigint, text) RENAME TO add_line;
ALTER FUNCTION memory.channel_messages_prevent_forgotten_reinsert() SET SCHEMA channels;
ALTER FUNCTION channels.channel_messages_prevent_forgotten_reinsert() RENAME TO messages_prevent_forgotten_reinsert;

-- Whether the extract refiner is done with a message that is not live. Live messages use the refiner's mark; earlier
-- ones are stored after newer ones, so no mark over ids can order them.
ALTER TABLE channels.messages ADD COLUMN history_read boolean NOT NULL DEFAULT false;
CREATE INDEX messages_history ON channels.messages (room_id, ts DESC, message_id DESC) WHERE NOT live AND NOT history_read;
CREATE INDEX messages_sender ON channels.messages (room_id, sender);
-- The import reads the collector's stored messages of one account, newest first.
CREATE INDEX messages_collected ON talk.messages
    ((native ->> 'platform'), (native ->> 'account'), ts DESC, message_id DESC)
    WHERE source = 'messages' AND forgotten_at IS NULL;

-- How far the one-time import of an account's earlier messages has come. The collector's stored messages up to id
-- `through` are finished. A scan under way covers those up to `upto` and goes on below (`at`, `id`), newest first.
CREATE TABLE channels.backfills (
    account_id bigint PRIMARY KEY REFERENCES channels.accounts (account_id) ON DELETE CASCADE,
    through bigint NOT NULL DEFAULT 0,
    upto bigint CHECK (upto > through),
    at timestamptz,
    id bigint,
    CHECK ((at IS NULL) = (id IS NULL)),
    CHECK (upto IS NOT NULL OR at IS NULL)
);

-- A name the collector uses for a connected account when it does not store the account's own key. The owner says which
-- account it is; nothing guesses.
CREATE TABLE channels.collector_names (
    channel text NOT NULL,
    name text NOT NULL,
    account_id bigint NOT NULL REFERENCES channels.accounts (account_id) ON DELETE CASCADE,
    PRIMARY KEY (channel, name)
);

-- What other domains may know of channel data. The three below are plain SQL without SECURITY DEFINER or SET, so
-- Postgres inlines them and a caller's condition still reaches the indexes; only functions of the owner call them.

-- Every message of every room the owner did not leave out, from before the account was connected or after. A room
-- summary starts from the same rows.
CREATE FUNCTION channels.included_messages()
    RETURNS TABLE (message_id bigint, room_id bigint, channel text, sender bigint, from_owner boolean, ts timestamptz,
                   text text, live boolean, history_read boolean, origin text, connected boolean, taken_part boolean)
    LANGUAGE sql STABLE
BEGIN ATOMIC
    SELECT m.message_id, m.room_id, own.channel, m.sender, s.read_since IS NOT NULL, m.ts, m.text, m.live, m.history_read,
        own.channel || ':' || coalesce(s.name, s.key) || ' in ' || coalesce(r.name, r.key),
        own.read_since IS NOT NULL,
        EXISTS (SELECT FROM channels.messages AS mine WHERE mine.room_id = r.room_id AND mine.sender = r.account_id)
    FROM channels.messages AS m
    JOIN channels.rooms AS r ON r.room_id = m.room_id
    JOIN channels.accounts AS own ON own.account_id = r.account_id
    JOIN channels.accounts AS s ON s.account_id = m.sender
    WHERE NOT r.left_out;
END;

CREATE FUNCTION channels.known_accounts()
    RETURNS TABLE (account_id bigint, channel text, key text, name text, connected boolean)
    LANGUAGE sql STABLE
BEGIN ATOMIC
    SELECT a.account_id, a.channel, a.key, a.name, a.read_since IS NOT NULL FROM channels.accounts AS a;
END;

CREATE FUNCTION channels.pass_state(of_channel text, of_node text)
    RETURNS TABLE (held_at timestamptz, failed_code text, told boolean)
    LANGUAGE sql STABLE
BEGIN ATOMIC
    SELECT p.held_at, p.failed_code, p.told FROM channels.passes AS p WHERE p.channel = of_channel AND p.node = of_node;
END;

CREATE FUNCTION channels.newest_message() RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT max(message_id) FROM channels.messages;
END;

-- A row when the message is stored, held against a delete until the caller's transaction ends, as a foreign key does.
CREATE FUNCTION channels.hold_message(target bigint) RETURNS SETOF bigint
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT message_id FROM channels.messages WHERE message_id = target FOR KEY SHARE;
$$;

-- The same, held against a change of its text too.
CREATE FUNCTION channels.lock_message(target bigint) RETURNS SETOF bigint
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT message_id FROM channels.messages WHERE message_id = target FOR SHARE;
$$;

CREATE FUNCTION channels.message_for_update(target bigint) RETURNS TABLE (room_id bigint, key text)
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.room_id, m.key FROM channels.messages AS m WHERE m.message_id = target FOR UPDATE;
$$;

CREATE FUNCTION channels.delete_message(target bigint) RETURNS void
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM channels.messages WHERE message_id = target;
$$;

-- Whether a to-do may show evidence from the message: its room is included, its account connected, and no reader of its
-- channel on hold.
CREATE FUNCTION channels.shown(target bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT FROM channels.included_messages() AS m
        WHERE m.message_id = target AND m.connected
            AND NOT EXISTS (SELECT FROM channels.passes AS p WHERE p.channel = m.channel AND p.held_at IS NOT NULL));
$$;

-- What channels asks of memory.
CREATE FUNCTION memory.extract_mark(of_subject text) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((SELECT mark::bigint FROM memory.refine_marks WHERE refiner = 'extract' AND subject = of_subject), 0);
$$;

CREATE FUNCTION memory.message_key_forgotten(room bigint, message_key text) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.forgotten
                   WHERE kind = 'chan' AND channel_room_id = room AND channel_key = message_key);
$$;

CREATE OR REPLACE FUNCTION channels.messages_prevent_forgotten_reinsert() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF memory.message_key_forgotten(NEW.room_id, NEW.key) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END $$;

-- The next live message for the extract refiner, in the order they were stored.
CREATE OR REPLACE FUNCTION channels.extract_next(zone text)
    RETURNS TABLE (message_id bigint, text text, date text, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m.message_id, m.text, to_char(m.ts AT TIME ZONE extract_next.zone, 'YYYY-MM-DD'), m.origin
    FROM channels.included_messages() AS m
    WHERE m.live AND m.taken_part AND m.message_id > (SELECT memory.extract_mark('channel'))
    ORDER BY m.message_id
    LIMIT 1;
END;

-- The next earlier message for it, newest first. It starts from the rooms the owner wrote in, because the messages of the
-- others stay unread and can be many.
CREATE FUNCTION channels.extract_history_next(zone text)
    RETURNS TABLE (message_id bigint, text text, date text, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT m.message_id, m.text, to_char(m.ts AT TIME ZONE extract_history_next.zone, 'YYYY-MM-DD'), m.origin
    FROM (
        SELECT unread.message_id
        FROM channels.rooms AS r
        CROSS JOIN LATERAL (
            SELECT e.message_id, e.ts FROM channels.messages AS e
            WHERE e.room_id = r.room_id AND NOT e.live AND NOT e.history_read
            ORDER BY e.ts DESC, e.message_id DESC LIMIT 1
        ) AS unread
        WHERE NOT r.left_out AND EXISTS (
            SELECT FROM channels.messages AS mine WHERE mine.room_id = r.room_id AND mine.sender = r.account_id)
        ORDER BY unread.ts DESC, unread.message_id DESC LIMIT 1
    ) AS newest
    JOIN channels.included_messages() AS m ON m.message_id = newest.message_id;
END;

-- Whether the refiner still has to finish an earlier message with this text; false once it is read, forgotten or left out.
CREATE FUNCTION channels.history_unread(target bigint, body text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM channels.included_messages() AS m
        WHERE m.message_id = target AND NOT m.live AND NOT m.history_read AND m.taken_part AND m.text = body);
END;

CREATE FUNCTION channels.history_done(target bigint) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE channels.messages SET history_read = true WHERE message_id = target AND NOT live;
$$;

-- An imported message has a new id for an old statement, so what was known at a deletion is told by when it was sent.
CREATE FUNCTION channels.history_sent_before(target bigint, moment timestamptz) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM channels.messages AS m WHERE m.message_id = target AND NOT m.live AND m.ts <= moment);
END;

CREATE OR REPLACE FUNCTION channels.notices_due(now timestamp with time zone)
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
        UPDATE channels.passes AS p SET told = true
        FROM on_channels AS o
        WHERE p.channel = o.channel AND NOT p.told AND p.failed_at > coalesce(p.good_at, '-infinity')
        RETURNING p.channel, p.node, p.failed_code, p.held_at IS NOT NULL AS held
    )
    SELECT 'channel_failing'::text,
        jsonb_build_object('channel', m.channel, 'machine', m.node, 'code', m.failed_code, 'held', m.held)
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
            greatest((SELECT max(p.good_at) FROM channels.passes AS p WHERE p.channel = o.channel),
                (SELECT min(r.at) FROM public.settings AS r
                 WHERE r.rev > coalesce((SELECT max(q.rev) FROM public.settings AS q
                                         WHERE q.settings -> 'channels' -> o.channel IS DISTINCT FROM 'true'::jsonb),
                                        0))) AS since
        FROM on_channels AS o
        WHERE NOT EXISTS (SELECT 1 FROM channels.passes AS h WHERE h.channel = o.channel AND h.held_at IS NOT NULL)
    ),
    due AS (
        SELECT s.channel, s.since FROM silent AS s
        WHERE s.since < notices_due.now - interval '1 day'
            AND (SELECT sil.since FROM channels.silences AS sil WHERE sil.channel = s.channel)
                IS DISTINCT FROM s.since
    ),
    told AS (
        INSERT INTO channels.silences AS sil (channel, since) SELECT d.channel, d.since FROM due AS d
        ON CONFLICT (channel) DO UPDATE SET since = EXCLUDED.since
        RETURNING sil.channel, sil.since
    )
    SELECT 'channel_silent'::text,
        jsonb_build_object('channel', t.channel, 'since', extract(epoch FROM t.since)::bigint)
    FROM told AS t;
END $function$;

-- An external line drawn from one channel message. memory writes it.
CREATE OR REPLACE FUNCTION channels.add_line(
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
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text,
                           '{}', add_line.source, '{}', 'used', NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text,
                               '{}', add_line.source, '{}', 'used', NULL, written.line_id,
                               add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $function$;

-- The bodies below keep their rules and read through the functions above; what they ask of `live` is gone.
CREATE OR REPLACE FUNCTION memory.promotion_evidence(line bigint)
RETURNS TABLE(channel boolean, message_id bigint, room text, body text, seen date)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT false, m.message_id, 'conversation:' || m.conversation_id, coalesce(m.content, ''), s.seen
    FROM memory.line_sources s JOIN talk.messages m USING (message_id)
    WHERE s.line_id = $1 AND m.forgotten_at IS NULL AND m.source = 'messages' AND m.grade = 'external'
        AND m.holder = s.holder
        AND s.holder = ANY (public.lina_current_holders())
        AND (m.scope = 'agents' OR m.agent_id = public.lina_current_agent())
    UNION ALL
    SELECT true, m.message_id, 'channel:' || m.room_id, m.text, m.ts::date
    FROM (
        SELECT s.message_id FROM memory.line_channel_sources s WHERE s.line_id = $1
        UNION
        SELECT e.channel_source FROM memory.line_events e WHERE e.line_id = $1 AND e.kind = 'repeated'
    ) AS src
    JOIN channels.included_messages() m USING (message_id)
    WHERE 'owner' = ANY (public.lina_current_holders()) AND m.taken_part
$$;

CREATE OR REPLACE FUNCTION memory.line_trust_evidence(ids bigint[])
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
                AND m.holder = l.holder
                AND s.holder = l.holder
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
                AND m.holder = l.holder
                AND s.holder = l.holder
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
                    AND m.holder = l.holder
                UNION
                SELECT 'channel:' || cm.room_id::text AS src_key
                FROM (
                    SELECT cs.message_id
                    FROM memory.line_channel_sources AS cs
                    WHERE cs.line_id = l.line_id
                    UNION
                    SELECT e.channel_source AS message_id
                    FROM memory.line_events AS e
                    WHERE e.line_id = l.line_id
                        AND e.kind = 'repeated'
                        AND e.channel_source IS NOT NULL
                ) AS ch
                JOIN channels.included_messages() AS cm ON cm.message_id = ch.message_id
                WHERE 'owner' = ANY (public.lina_current_holders())
                    -- A collector's message with the text of a channel message counts as its copy, by the rule confirmation uses,
                    -- not as a second source. That also joins separate messages with one text: the count errs low.
                    AND NOT EXISTS (
                        SELECT FROM memory.line_sources AS ls
                        JOIN talk.messages AS m ON m.message_id = ls.message_id
                        WHERE ls.line_id = l.line_id AND m.source = 'messages' AND m.forgotten_at IS NULL
                            AND m.holder = l.holder AND memory.copied_evidence(m.content, cm.text))
            ) AS distinct_sources
        ) AS independent_sources
    FROM memory.lines AS l
    WHERE l.line_id = ANY(ids)
        AND l.state IN ('current', 'contested')
        AND l.agent_id IN ('*', public.lina_current_agent())
        AND l.holder = ANY (public.lina_current_holders());
END;

CREATE OR REPLACE FUNCTION memory.search_channels(terms text[], by_channel text, by_person text, n integer)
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
    allowed AS (
        SELECT 'owner' = ANY (public.lina_current_holders()) AS ok
    ),
    direct_people AS (
        SELECT p.person_id
        FROM params CROSS JOIN allowed CROSS JOIN memory.people AS p
        WHERE allowed.ok AND params.who IS NOT NULL AND NOT p.owner
            AND (
                (params.who ~ '^roster:[1-9][0-9]{0,17}$' AND p.person_id = substr(params.who, 8)::bigint)
                OR memory.fold(p.name) = memory.fold(params.who)
                OR EXISTS (
                    SELECT 1 FROM memory.person_links AS l
                    JOIN channels.known_accounts() AS a USING (account_id)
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
                        AND pg.holder = 'owner'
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
        FROM params CROSS JOIN allowed CROSS JOIN channels.known_accounts() AS a
        WHERE allowed.ok AND params.who IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM linked_accounts)
            AND params.who !~ '^roster:[1-9][0-9]{0,17}$'
            AND NOT a.connected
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
            m.origin,
            m.text, 0::bigint AS terms
        FROM params
        CROSS JOIN allowed
        CROSS JOIN channels.included_messages() AS m
        WHERE allowed.ok AND cardinality(params.terms) = 0
            AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
            AND (params.ch IS NULL OR memory.fold(m.channel) = memory.fold(params.ch))
            AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
        UNION ALL
        SELECT found.message_id, found.ts, found.origin, found.text, count(*) AS terms
        FROM params, allowed, unnest(params.terms) AS term,
            LATERAL (
                SELECT m.message_id, m.ts,
                    m.origin,
                    m.text
                FROM channels.included_messages() AS m
                WHERE allowed.ok AND memory.grams(m.text) @> memory.grams(term)
                    AND length(m.text) <= 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND (params.ch IS NULL OR memory.fold(m.channel) = memory.fold(params.ch))
                    AND (params.who IS NULL OR m.sender IN (SELECT account_id FROM person_accounts))
                    AND strpos(memory.fold(m.text), term) > 0
                UNION ALL
                SELECT m.message_id, m.ts,
                    m.origin,
                    m.text
                FROM channels.included_messages() AS m
                WHERE allowed.ok AND length(m.text) > 20000
                    AND (params.ch IS NOT NULL OR params.who IS NOT NULL)
                    AND (params.ch IS NULL OR memory.fold(m.channel) = memory.fold(params.ch))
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

CREATE OR REPLACE FUNCTION memory.open_channel_message(id bigint, at integer, chars integer)
    RETURNS TABLE (date text, text text, length integer, origin text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT to_char(m.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
        substr(m.text, open_channel_message.at + 1, open_channel_message.chars),
        length(m.text),
        m.origin
    FROM channels.included_messages() AS m
    WHERE m.message_id = open_channel_message.id
        AND 'owner' = ANY (public.lina_current_holders());
END;

CREATE OR REPLACE FUNCTION memory.line_channel_refs(line bigint) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(
        ARRAY(SELECT 'chan:' || s.message_id
              FROM memory.line_channel_sources AS s
              JOIN channels.included_messages() AS m USING (message_id)
              WHERE s.line_id = line_channel_refs.line
                  AND 'owner' = ANY (public.lina_current_holders())
                  AND EXISTS (SELECT 1 FROM memory.lines AS l
                              WHERE l.line_id = line_channel_refs.line
                                  AND l.agent_id IN ('*', public.lina_current_agent())
                                  AND l.holder = ANY (public.lina_current_holders()))
              ORDER BY s.message_id),
        '{}'::text[]);
END;

CREATE OR REPLACE FUNCTION memory.add_channel_line_sources(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    distinct_sources bigint[];
    found_count integer;
    sender_count integer;
    unlinked_count integer;
    person_count integer;
    res record;
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'channel sources are owner-only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT array_agg(DISTINCT id ORDER BY id) INTO distinct_sources
    FROM unnest(coalesce(add_channel_line_sources.sources, '{}'::bigint[])) AS id
    WHERE id IS NOT NULL;
    IF distinct_sources IS NULL OR cardinality(distinct_sources) = 0 THEN
        RAISE EXCEPTION 'channel line requires at least one channel message'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT count(*),
        count(DISTINCT m.sender) FILTER (WHERE NOT m.from_owner),
        count(DISTINCT m.sender) FILTER (WHERE NOT m.from_owner AND l.person_id IS NULL),
        count(DISTINCT l.person_id) FILTER (WHERE NOT m.from_owner AND l.person_id IS NOT NULL)
    INTO found_count, sender_count, unlinked_count, person_count
    FROM channels.included_messages() AS m
    LEFT JOIN memory.person_links AS l ON l.account_id = m.sender
    WHERE m.message_id = ANY (distinct_sources);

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
            AND l.holder = 'owner'
            AND l.grade = 'external'
    ) THEN
        SELECT count(DISTINCT m.sender) FILTER (WHERE NOT m.from_owner),
            count(DISTINCT m.sender) FILTER (WHERE NOT m.from_owner AND l.person_id IS NULL),
            count(DISTINCT l.person_id) FILTER (WHERE NOT m.from_owner AND l.person_id IS NOT NULL)
        INTO sender_count, unlinked_count, person_count
        FROM (
            SELECT unnest(distinct_sources) AS message_id
            UNION
            SELECT s.message_id FROM memory.line_channel_sources AS s WHERE s.line_id = res.line_id
        ) AS combined
        JOIN channels.included_messages() AS m USING (message_id)
        LEFT JOIN memory.person_links AS l ON l.account_id = m.sender;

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

CREATE OR REPLACE FUNCTION memory.lock_extraction_message(job_kind text, target bigint, token uuid)
    RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM memory.extraction_jobs
                   WHERE kind = job_kind AND item = target AND claim = token) THEN
        RETURN;
    END IF;
    IF job_kind = 'kept' THEN
        PERFORM FROM talk.messages WHERE message_id = target AND source = 'messages' FOR SHARE;
    ELSIF job_kind = 'channel' THEN
        PERFORM FROM channels.lock_message(target);
    END IF;
END $$;

CREATE OR REPLACE FUNCTION memory.forget_channel(target_chan bigint, order_message bigint, actor_person text)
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
    FROM channels.message_for_update(target_chan) AS cm;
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
    PERFORM channels.delete_message(target_chan);

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;

CREATE OR REPLACE FUNCTION memory.forget_page(target_slug text, include_history boolean, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, page_id bigint, page_path text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_page record;
    prev_tomb record;
    affected_lines bigint[];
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

        IF prev_tomb.agent_id = '*' THEN
            INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
        END IF;

        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], ARRAY[upgrade_slug], '{}'::text[]);

        RETURN QUERY SELECT 'forgotten'::text, prev_tomb.page_id, prev_tomb.page_path;
        RETURN;
    END IF;

    IF (row_page.agent_id = '*' OR row_page.path IS NOT NULL) AND actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT l.line_id), '{}') INTO affected_lines
    FROM memory.lines AS l
    WHERE l.page_slug = row_page.slug;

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
        channels.newest_message())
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
    IF row_page.agent_id = '*' THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    END IF;
    DELETE FROM memory.pages WHERE memory.pages.page_id = row_page.page_id;

    PERFORM talk.forget_quoted_results(affected_lines, '{}'::bigint[], ARRAY[row_page.slug], '{}'::text[]);

    RETURN QUERY SELECT 'forgotten'::text, row_page.page_id, row_page.path;
END $$;

-- An earlier message brought in after a page was forgotten does not bring the page back.
CREATE OR REPLACE FUNCTION memory.extraction_page(subject_type text, subject_name text, intake text, input_id bigint)
    RETURNS SETOF text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || subject_type || ':*', 0));
    IF EXISTS (
        SELECT FROM memory.forgotten f WHERE f.agent_id = '*'
            AND (input_id <= CASE intake WHEN 'source' THEN f.page_source_through
                    WHEN 'kept' THEN f.page_message_through WHEN 'channel' THEN f.page_channel_through END
                OR (intake = 'channel' AND channels.history_sent_before(input_id, f.forgotten_at)))
            AND f.page_names @> ARRAY[sha256(convert_to(subject_type || ':' || memory.name_key(subject_name), 'UTF8'))]
    ) THEN
        RETURN;
    END IF;
    RETURN NEXT memory.page_for(subject_type, subject_name, '{}', false, intake = 'source');
END $$;

CREATE OR REPLACE FUNCTION permissions.decisions_cite() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    cited record;
BEGIN
    IF jsonb_typeof(NEW.evidence -> 'sources') <> 'array' OR EXISTS (
        SELECT FROM jsonb_array_elements(NEW.evidence -> 'sources') AS s(ref)
        WHERE jsonb_typeof(s.ref) <> 'object' OR s.ref - ARRAY['kind', 'id'] <> '{}'
            OR jsonb_typeof(s.ref -> 'kind') IS DISTINCT FROM 'string'
            OR jsonb_typeof(s.ref -> 'id') IS DISTINCT FROM 'number' OR s.ref ->> 'id' !~ '^[0-9]+$'
    ) THEN
        RAISE EXCEPTION 'evidence.sources is a list of {"kind", "id"}: the ids of stored sources, never their text'
            USING ERRCODE = 'check_violation';
    END IF;
    -- A row before the rows a delete of it takes along, the order such a delete locks them in: the other order
    -- can leave the writer and the delete each waiting for the other.
    FOR cited IN
        SELECT s.ref ->> 'kind' AS kind, (s.ref ->> 'id')::bigint AS id
        FROM jsonb_array_elements(NEW.evidence -> 'sources') AS s(ref)
        GROUP BY 1, 2
        ORDER BY array_position(ARRAY['message', 'channel_message', 'source', 'span', 'line'], s.ref ->> 'kind'), 2
    LOOP
        CASE cited.kind
            WHEN 'message' THEN
                PERFORM FROM talk.messages WHERE message_id = cited.id FOR KEY SHARE;
            WHEN 'source' THEN
                PERFORM FROM memory.sources WHERE source_id = cited.id FOR KEY SHARE;
            WHEN 'span' THEN
                PERFORM FROM memory.spans WHERE span_id = cited.id FOR KEY SHARE;
            WHEN 'line' THEN
                PERFORM FROM memory.lines WHERE line_id = cited.id FOR KEY SHARE;
            WHEN 'channel_message' THEN
                PERFORM FROM channels.hold_message(cited.id);
            ELSE
                RAISE EXCEPTION 'a decision cites no source of kind %', cited.kind USING ERRCODE = 'check_violation';
        END CASE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'the decision cites % %, which is not stored', cited.kind, cited.id
                USING ERRCODE = 'foreign_key_violation';
        END IF;
    END LOOP;
    RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION goals.todo_evidence_shown(todo uuid) RETURNS TABLE (kind text, line text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.kind, e.line
    FROM goals.todo_evidence AS e
    JOIN goals.todos AS w ON w.todo_id = e.todo_id
    WHERE e.todo_id = todo_evidence_shown.todo AND w.shown_at IS NOT NULL AND channels.shown(e.source);
$$;

CREATE OR REPLACE FUNCTION talk.settle_mail_report() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    q public.mail_report_questions;
    args text;
BEGIN
    DELETE FROM public.mail_report_questions WHERE turn_id=NEW.turn_id RETURNING * INTO q;
    IF NOT FOUND OR NEW.state <> 'complete' THEN RETURN NULL; END IF;
    IF (SELECT count(*) FROM talk.tool_calls WHERE turn_id=NEW.turn_id) <> 1 THEN RETURN NULL; END IF;
    SELECT call->'function'->>'arguments' INTO args FROM talk.messages m
        CROSS JOIN LATERAL jsonb_array_elements(m.tool_calls) AS call
        JOIN talk.tool_calls c ON c.turn_id=NEW.turn_id AND c.call_id=call->>'id'
        WHERE m.turn_id=NEW.turn_id AND m.role='assistant' AND m.forgotten_at IS NULL
        AND c.state='done' AND c.tool_name='routine_report_failure';
    BEGIN
        IF args::jsonb IS DISTINCT FROM jsonb_build_object('source','mail_count','reason',q.code) THEN RETURN NULL; END IF;
    EXCEPTION WHEN data_exception THEN
        RETURN NULL;
    END;
    UPDATE public.fires f SET quiet=true
        FROM public.routines r JOIN memory.routine_bindings b USING(routine_id)
        JOIN public.mail_period_declarations d ON d.binding_id=b.id
        CROSS JOIN channels.pass_state('mail', 'core') p
        JOIN talk.notices n ON n.notice_id=q.notice_id AND n.at>=p.held_at AND n.kind='channel_failing'
        WHERE f.turn_id=NEW.turn_id AND f.routine_id=r.routine_id AND f.outcome='failed' AND f.reason=q.code
        AND r.keeper=NEW.agent_id AND r.conversation_id=NEW.conversation_id AND r.state='on'
        AND b.id=q.binding_id AND b.revision=r.routine_revision AND d.released_at IS NULL
        AND p.held_at=q.held_at AND p.failed_code=q.code AND p.told AND n.data->>'code'=q.code
        AND q.settings_rev=(SELECT max(rev) FROM public.settings);
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION public.intake_sender_on_roster(sender text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER
    SET search_path = pg_catalog, public
AS $$
    SELECT EXISTS (
        SELECT 1 FROM channels.known_accounts()
        WHERE key = sender OR name = sender
    ) OR EXISTS (
        SELECT 1 FROM memory.people
        WHERE name = sender
    );
$$;

REVOKE ALL ON FUNCTION channels.included_messages(), channels.known_accounts(), channels.pass_state(text, text),
    channels.newest_message(), channels.hold_message(bigint), channels.lock_message(bigint),
    channels.message_for_update(bigint), channels.delete_message(bigint), channels.shown(bigint),
    channels.extract_history_next(text), channels.history_unread(bigint, text), channels.history_done(bigint),
    channels.history_sent_before(bigint, timestamptz), memory.extract_mark(text),
    memory.message_key_forgotten(bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION channels.extract_history_next(text), channels.history_unread(bigint, text),
    channels.history_done(bigint), channels.history_sent_before(bigint, timestamptz) TO lina_app;
