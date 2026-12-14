-- The message tables allocate IDs independently. Either foreign key can establish a confirmation.
ALTER TABLE memory.lines
    ADD COLUMN confirmed_by_channel bigint REFERENCES memory.channel_messages (message_id) ON DELETE SET NULL,
    ADD CONSTRAINT one_confirmation CHECK (confirmed_by IS NULL OR confirmed_by_channel IS NULL),
    ADD COLUMN confirmed boolean GENERATED ALWAYS AS
        (confirmed_by IS NOT NULL OR confirmed_by_channel IS NOT NULL) STORED;

-- Keep message text inside the store. An exact repeat has a channel event but no second source row.
CREATE FUNCTION memory.promotion_evidence(line bigint)
RETURNS TABLE(channel boolean, message_id bigint, room text, body text, seen date)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT false, m.message_id, 'conversation:' || m.conversation_id, coalesce(m.content, ''), s.seen
    FROM memory.line_sources s JOIN talk.messages m USING (message_id)
    WHERE s.line_id = $1 AND m.forgotten_at IS NULL AND m.source = 'messages' AND m.grade = 'external'
        AND (m.scope = 'agents' OR m.agent_id = public.lina_current_agent())
    UNION ALL
    SELECT true, m.message_id, 'channel:' || r.room_id, m.text, m.ts::date
    FROM (
        SELECT s.message_id FROM memory.line_channel_sources s WHERE s.line_id = $1
        UNION
        SELECT e.channel_source FROM memory.line_events e WHERE e.line_id = $1 AND e.kind = 'repeated'
    ) AS src
    JOIN memory.channel_messages m USING (message_id)
    JOIN memory.channel_rooms r USING (room_id)
    WHERE m.live AND NOT r.left_out AND EXISTS (
        SELECT FROM memory.channel_messages mine WHERE mine.room_id = r.room_id AND mine.sender = r.account_id
    )
$$;
REVOKE ALL ON FUNCTION memory.promotion_evidence(bigint) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.promotion_sources(line bigint)
RETURNS TABLE(channel boolean, message_id bigint, room text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.channel, e.message_id, e.room
    FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
    WHERE l.line_id = $1 AND l.grade = 'external' AND l.agent_id IN ('*', public.lina_current_agent())
$$;
REVOKE ALL ON FUNCTION memory.promotion_sources(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.promotion_sources(bigint) TO lina_app;

CREATE FUNCTION memory.copied_evidence(a text, b text) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH folded AS (
        SELECT btrim(regexp_replace(lower(normalize(a, NFKC)), '[[:space:]]+', ' ', 'g')) AS x,
               btrim(regexp_replace(lower(normalize(b, NFKC)), '[[:space:]]+', ' ', 'g')) AS y
    )
    SELECT x = y OR EXISTS (
        SELECT FROM generate_series(1, char_length(x) - 39) AS i WHERE strpos(y, substr(x, i, 40)) > 0
    ) FROM folded
$$;
REVOKE ALL ON FUNCTION memory.copied_evidence(text, text) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.confirm_line(line bigint, by bigint, is_channel boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    target_page text;
    candidate_room text;
    candidate_body text;
    owner_message boolean := false;
BEGIN
    SELECT l.page_slug INTO target_page FROM memory.lines l
    WHERE l.line_id = $1 AND l.grade = 'external' AND l.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND OR is_channel IS NULL THEN
        RAISE EXCEPTION 'not a readable external line' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF is_channel THEN
        SELECT e.room, e.body INTO candidate_room, candidate_body
        FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
        WHERE l.page_slug = target_page AND l.grade = 'external' AND l.agent_id IN ('*', public.lina_current_agent())
            AND e.channel AND e.message_id = $2 LIMIT 1;
    ELSE
        SELECT 'conversation:' || m.conversation_id, coalesce(m.content, ''), m.grade = 'owner'
        INTO candidate_room, candidate_body, owner_message
        FROM talk.messages m WHERE m.message_id = $2 AND m.forgotten_at IS NULL
            AND ((m.agent_id = public.lina_current_agent() AND m.speaker = 'owner' AND m.grade = 'owner')
                OR (m.source = 'messages' AND m.grade = 'external'
                    AND (m.scope = 'agents' OR m.agent_id = public.lina_current_agent())));
    END IF;
    IF NOT FOUND OR (NOT owner_message AND (candidate_room IS NULL OR NOT coalesce((
        SELECT bool_and(s.room <> candidate_room AND
            (NOT (is_channel OR s.channel) OR NOT memory.copied_evidence(candidate_body, s.body)))
        FROM memory.promotion_evidence($1) s
    ), false))) THEN
        RAISE EXCEPTION 'message does not confirm the line' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE memory.lines SET confirmed_by = CASE WHEN NOT is_channel THEN $2 END,
        confirmed_by_channel = CASE WHEN is_channel THEN $2 END WHERE line_id = $1 AND NOT confirmed;
    IF FOUND THEN
        INSERT INTO memory.line_events (line_id, kind, sources, channel_source)
        VALUES ($1, 'confirmed', CASE WHEN is_channel THEN '{}'::bigint[] ELSE ARRAY[$2] END, CASE WHEN is_channel THEN $2 END);
    END IF;
END $$;
REVOKE ALL ON FUNCTION memory.confirm_line(bigint, bigint, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.confirm_line(bigint, bigint, boolean) TO lina_app;

CREATE OR REPLACE FUNCTION memory.confirm_line(line bigint, by bigint) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT memory.confirm_line($1, $2, false)
$$;

CREATE OR REPLACE FUNCTION memory.confirm_repeated() RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH sources AS MATERIALIZED (
        SELECT l.line_id, e.*, first_value(e.room) OVER (
            PARTITION BY l.line_id ORDER BY e.seen, e.channel, e.message_id
        ) AS first_room
        FROM memory.lines l CROSS JOIN LATERAL memory.promotion_evidence(l.line_id) e
        WHERE l.grade = 'external' AND NOT l.confirmed AND l.agent_id IN ('*', public.lina_current_agent())
    ), candidates AS (
        SELECT DISTINCT ON (s.line_id) s.line_id, s.channel, s.message_id
        FROM sources s WHERE s.room <> s.first_room AND NOT EXISTS (
            SELECT FROM sources other WHERE other.line_id = s.line_id
                AND (other.channel, other.message_id) <> (s.channel, s.message_id)
                AND memory.copied_evidence(s.body, other.body)
        ) ORDER BY s.line_id, s.seen DESC, s.channel DESC, s.message_id DESC
    ), changed AS (
        UPDATE memory.lines l SET confirmed_by = CASE WHEN NOT c.channel THEN c.message_id END,
            confirmed_by_channel = CASE WHEN c.channel THEN c.message_id END
        FROM candidates c WHERE l.line_id = c.line_id AND NOT l.confirmed
        RETURNING l.line_id, l.confirmed_by, l.confirmed_by_channel
    )
    INSERT INTO memory.line_events (line_id, kind, sources, channel_source)
    SELECT line_id, 'confirmed', CASE WHEN confirmed_by IS NULL THEN '{}'::bigint[] ELSE ARRAY[confirmed_by] END,
        confirmed_by_channel FROM changed
$$;
