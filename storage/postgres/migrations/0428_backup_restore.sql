-- Scheduled backups and a restore that keeps newer withdrawals (lina#2225).
-- Rollback: DROP TRIGGER keep_server_changes ON world.agents; DROP FUNCTION world.keep_server_changes();
--     DELETE FROM goals.spend_cards WHERE goal_id IS NULL; ALTER TABLE goals.spend_cards
--         DROP CONSTRAINT spend_cards_goal, ALTER COLUMN goal_id SET NOT NULL;
--     DROP TABLE world.agent_server_changes, public.backup_runs, public.installation;
--     recreate memory.forget_check_order(bigint, text) as in 0321_forget_source.sql;
--     recreate memory.extraction_page(text, text, text, bigint) as in 0384_channel_records.sql;
--     DROP TRIGGER forgotten_keep_source_keys ON memory.forgotten;
--     DROP FUNCTION memory.message_withdrawn(bigint), memory.spans_withdrawn(bigint[]),
--         memory.page_withdrawn(text, boolean, bigint[]);
--     DROP FUNCTION memory.forgotten_keep_source_keys(), memory.end_earlier_lines(bigint[]),
--         memory.extraction_input(text, bigint),
--         talk.message_identity(bigint), channels.message_identity(bigint);
--     ALTER TABLE memory.forgotten DROP COLUMN source_keys, DROP COLUMN earlier_lines;
--     ALTER TABLE memory.forgotten ALTER COLUMN order_message_id SET NOT NULL, once no replayed row is left;
--     ALTER TABLE public.nodes DROP COLUMN withdrawn_tokens.

-- Which installation this store is. Ids in a withdrawal name rows of one installation only, so a restore never
-- replays another installation's.
CREATE TABLE public.installation (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    installation_id uuid NOT NULL DEFAULT gen_random_uuid(),
    -- Which copy of it: a restored store gets another one, so it never writes over the original's backups by itself.
    copy_id uuid NOT NULL DEFAULT gen_random_uuid()
);
INSERT INTO public.installation DEFAULT VALUES;
GRANT SELECT ON public.installation TO lina_app;

-- One row for each backup the core started by itself. The last good one says when the next is due.
CREATE TABLE public.backup_runs (
    backup_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    target text NOT NULL,
    started_at timestamptz NOT NULL,
    finished_at timestamptz,
    failure text,
    -- What the store named and nothing held when a good one was taken, one line each.
    lost text[] NOT NULL DEFAULT '{}',
    CHECK (failure IS NULL OR finished_at IS NOT NULL)
);
GRANT SELECT, INSERT, UPDATE ON public.backup_runs TO lina_app;

-- The digest of each token a removal or a renewal took back. The row itself forgets the old token, and a backup made
-- before still has it in force.
ALTER TABLE public.nodes ADD COLUMN withdrawn_tokens bytea[] NOT NULL DEFAULT '{}';

-- When a tool server last came onto an agent's list or left it. The list itself keeps no time, and a backup made before a
-- removal still has the server on it. A trigger writes this, so no way to change the list can leave it out.
CREATE TABLE world.agent_server_changes (
    agent_id text NOT NULL REFERENCES world.agents (agent_id),
    route text NOT NULL,
    listed boolean NOT NULL,
    changed_at timestamptz NOT NULL,
    PRIMARY KEY (agent_id, route)
);
CREATE FUNCTION world.keep_server_changes() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO world.agent_server_changes AS c (agent_id, route, listed, changed_at)
    SELECT NEW.agent_id, s.route, s.route = ANY (NEW.mcp_servers), clock_timestamp()
    FROM (SELECT DISTINCT unnest(OLD.mcp_servers || NEW.mcp_servers)) AS s(route)
    WHERE (s.route = ANY (OLD.mcp_servers)) IS DISTINCT FROM (s.route = ANY (NEW.mcp_servers))
    ON CONFLICT (agent_id, route) DO UPDATE SET listed = excluded.listed, changed_at = excluded.changed_at;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION world.keep_server_changes() FROM PUBLIC;
CREATE TRIGGER keep_server_changes AFTER INSERT OR UPDATE OF mcp_servers ON world.agents
    FOR EACH ROW EXECUTE FUNCTION world.keep_server_changes();

-- An allowance or limit lowered after a backup is lowered again by the restore. The goal it was approved in can be newer
-- than the backup, and both hold for all goals.
ALTER TABLE goals.spend_cards ALTER COLUMN goal_id DROP NOT NULL,
    ADD CONSTRAINT spend_cards_goal CHECK (goal_id IS NOT NULL OR kind IN ('standing', 'caps'));

-- A withdrawal made after a backup is replayed into the restored store, which lacks the message that ordered it.
ALTER TABLE memory.forgotten ALTER COLUMN order_message_id DROP NOT NULL;
COMMENT ON COLUMN memory.forgotten.order_message_id IS
    'The message that ordered it. NULL for a withdrawal a restore replayed: that message is newer than the backup.';

-- No order is the store owner replaying one. session_user stays the login role inside SECURITY DEFINER functions, so
-- lina_app cannot reach that branch.
CREATE OR REPLACE FUNCTION memory.forget_check_order(order_message bigint, actor_person text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT CASE WHEN forget_check_order.order_message IS NULL
        THEN (SELECT r.rolsuper FROM pg_catalog.pg_roles AS r WHERE r.rolname = session_user)
        ELSE EXISTS (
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
        )
    END;
END;
REVOKE ALL ON FUNCTION memory.forget_check_order(bigint, text) FROM PUBLIC;

-- A restored store reads again what came after its backup, and those messages get other ids. The messenger's own keys name
-- a message in every copy of the store, and only their digest is kept.
CREATE FUNCTION channels.message_identity(target bigint) RETURNS TABLE (key bytea, sent timestamptz)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT sha256(convert_to(jsonb_build_array(own.channel, own.key, r.key, m.key)::text, 'UTF8')), m.ts
    FROM channels.messages AS m
    JOIN channels.rooms AS r ON r.room_id = m.room_id
    JOIN channels.accounts AS own ON own.account_id = r.account_id
    WHERE m.message_id = target;
END;

-- The same for a message the collector kept, whose uid is a digest already.
CREATE FUNCTION talk.message_identity(target bigint) RETURNS TABLE (key bytea, sent timestamptz)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT sha256(convert_to(m.uid, 'UTF8')), coalesce(m.ts, m.observed_at) FROM talk.messages AS m
    WHERE m.message_id = target;
END;

-- What memory.extraction_page reads, by the kind of its job. A tool result is named by what makes a later reading of it
-- the same one to the refiner.
CREATE FUNCTION memory.extraction_input(intake text, input_id bigint) RETURNS TABLE (key bytea, sent timestamptz)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT i.key, i.sent FROM channels.message_identity(input_id) AS i WHERE intake = 'channel'
    UNION ALL
    SELECT i.key, i.sent FROM talk.message_identity(input_id) AS i WHERE intake = 'kept'
    UNION ALL
    SELECT sha256(convert_to(jsonb_build_array(s.kind, s.origin, s.sha256)::text, 'UTF8')), s.read_at
    FROM memory.sources AS s WHERE intake = 'source' AND s.source_id = input_id;
END;
REVOKE ALL ON FUNCTION channels.message_identity(bigint), talk.message_identity(bigint),
    memory.extraction_input(text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION channels.message_identity(bigint), talk.message_identity(bigint),
    memory.extraction_input(text, bigint) TO lina_app;

ALTER TABLE memory.forgotten ADD COLUMN source_keys bytea[], ADD COLUMN earlier_lines bigint[];
COMMENT ON COLUMN memory.forgotten.source_keys IS
    'For a line or a page: the keys memory.extraction_input gives the messages and tool results its lines were drawn from.';
COMMENT ON COLUMN memory.forgotten.earlier_lines IS
    'For a line: the lines of the same fact that had given way before the forget. A backup can hold them as current.';

-- The sources of a line go with it, so they are read when the row of the line or of its page is written, just before.
CREATE FUNCTION memory.forgotten_keep_source_keys() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone bigint[];
BEGIN
    IF NEW.kind = 'line' THEN
        -- A forget writes one row for each source of the line, all with the same keys.
        SELECT f.source_keys, f.earlier_lines INTO NEW.source_keys, NEW.earlier_lines FROM memory.forgotten AS f
            WHERE f.kind = 'line' AND f.target_key = NEW.target_key AND f.order_message_id = NEW.order_message_id
            LIMIT 1;
        IF FOUND THEN
            RETURN NEW;
        END IF;
        -- A fact told again on a later day ends the earlier line, which keeps its own message. Read alone, that message
        -- would make the fact current again. A contested line is another fact and stays.
        gone := ARRAY(SELECT l.line_id FROM memory.lines AS own
            JOIN memory.lines AS l ON l.line_id = own.line_id OR l.replaced_by = own.line_id
                OR (l.page_slug = own.page_slug AND (memory.fold(l.text) = memory.fold(own.text)
                    OR (l.state NOT IN ('current', 'contested')
                        AND memory.fold(l.subject_key) = memory.fold(own.subject_key))))
            WHERE own.line_id = substr(NEW.target_key, 6)::bigint);
        NEW.earlier_lines := ARRAY(SELECT l.line_id FROM memory.lines AS l
            WHERE l.line_id = ANY (gone) AND 'line:' || l.line_id <> NEW.target_key
                AND l.state NOT IN ('current', 'contested') ORDER BY l.line_id);
    ELSE
        gone := ARRAY(SELECT l.line_id FROM memory.lines AS l WHERE l.page_slug = NEW.page_slug);
    END IF;
    NEW.source_keys := (
        SELECT array_agg(DISTINCT i.key)
        FROM (SELECT 'channel' AS intake, c.message_id FROM memory.line_channel_sources AS c
              WHERE c.line_id = ANY (gone)
              UNION ALL
              -- A message that only repeated a line is in its events alone.
              SELECT 'channel', e.channel_source FROM memory.line_events AS e
              WHERE e.line_id = ANY (gone) AND e.kind = 'repeated'
              UNION ALL
              SELECT 'kept', k.message_id FROM memory.line_sources AS k WHERE k.line_id = ANY (gone)
              UNION ALL
              SELECT 'source', p.source_id FROM memory.line_sources AS k JOIN memory.spans AS p USING (span_id)
              WHERE k.line_id = ANY (gone)) AS s,
            memory.extraction_input(s.intake, s.message_id) AS i);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.forgotten_keep_source_keys() FROM PUBLIC;
CREATE TRIGGER forgotten_keep_source_keys BEFORE INSERT ON memory.forgotten
    FOR EACH ROW WHEN (NEW.kind IN ('line', 'page', 'page_history') AND NEW.source_keys IS NULL)
    EXECUTE FUNCTION memory.forgotten_keep_source_keys();

-- What a later telling of a fact had ended before the person forgot it can be current in the backup, and that telling is
-- not read again. The restore ends it as the lost store had, and clears the page text made from it.
CREATE FUNCTION memory.end_earlier_lines(earlier bigint[]) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone record;
BEGIN
    FOR gone IN
        UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'superseded', contested_with = NULL
        WHERE line_id = ANY (earlier) AND state IN ('current', 'contested') RETURNING line_id, page_slug, text
    LOOP
        PERFORM memory.clear_compiled_history(gone.page_slug,
            (SELECT min(e.event_id) FROM memory.line_events AS e WHERE e.line_id = gone.line_id))
            WHERE gone.page_slug IS NOT NULL;
        INSERT INTO memory.line_events (line_id, kind, reason, before)
        VALUES (gone.line_id, 'ended', 'superseded', left(gone.text, 300));
    END LOOP;
    UPDATE memory.lines SET state = 'current', contested_with = NULL
    WHERE state = 'contested' AND contested_with = ANY (earlier);
END $$;
REVOKE ALL ON FUNCTION memory.end_earlier_lines(bigint[]) FROM PUBLIC;

-- A withdrawal a restore replayed has no order. It blocks by when a message was sent and by its key, because the ids it
-- names are those of the lost store. Any other blocks as before.
CREATE OR REPLACE FUNCTION memory.extraction_page(subject_type text, subject_name text, intake text, input_id bigint)
    RETURNS SETOF text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    input record;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || subject_type || ':*', 0));
    SELECT i.key, i.sent INTO input FROM memory.extraction_input(intake, input_id) AS i;
    IF EXISTS (
        SELECT FROM memory.forgotten f WHERE f.agent_id = '*'
            AND (input_id <= CASE intake WHEN 'source' THEN f.page_source_through
                    WHEN 'kept' THEN f.page_message_through WHEN 'channel' THEN f.page_channel_through END
                OR (intake = 'channel' AND channels.history_sent_before(input_id, f.forgotten_at))
                OR (f.order_message_id IS NULL AND input.sent <= f.forgotten_at))
            AND f.page_names @> ARRAY[sha256(convert_to(subject_type || ':' || memory.name_key(subject_name), 'UTF8'))]
    ) OR EXISTS (
        SELECT FROM memory.forgotten f
        WHERE f.order_message_id IS NULL AND input.key = ANY (f.source_keys)
    ) THEN
        RETURN;
    END IF;
    RETURN NEXT memory.page_for(subject_type, subject_name, '{}', false, intake = 'source');
END $$;

-- Whether a restore replayed the forget of a line drawn from this stored message, or of its page. The refiners that read a
-- conversation ask it: what was unread at the backup is read again.
CREATE FUNCTION memory.message_withdrawn(message bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM memory.forgotten AS f, memory.extraction_input('kept', message) AS i
        WHERE f.order_message_id IS NULL AND i.key = ANY (f.source_keys));
END;

-- The same for the tool results these spans are passages of. The learning review writes lines from them.
CREATE FUNCTION memory.spans_withdrawn(spans bigint[]) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM memory.forgotten AS f, memory.spans AS p, memory.extraction_input('source', p.source_id) AS i
        WHERE p.span_id = ANY (spans) AND f.order_message_id IS NULL AND i.key = ANY (f.source_keys));
END;

-- Whether a restore replayed the forget of the page memory.page_of gives, and one of these messages was sent before it.
CREATE FUNCTION memory.page_withdrawn(subject text, own boolean, messages bigint[]) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM memory.forgotten AS f, unnest(messages) AS m(id), memory.extraction_input('kept', m.id) AS i
        WHERE f.kind IN ('page', 'page_history') AND f.order_message_id IS NULL AND i.sent <= f.forgotten_at
            AND f.page_slug = subject || CASE WHEN own THEN '@' || public.lina_current_agent() ELSE '' END);
END;
REVOKE ALL ON FUNCTION memory.message_withdrawn(bigint), memory.spans_withdrawn(bigint[]),
    memory.page_withdrawn(text, boolean, bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.message_withdrawn(bigint), memory.spans_withdrawn(bigint[]),
    memory.page_withdrawn(text, boolean, bigint[]) TO lina_app;
