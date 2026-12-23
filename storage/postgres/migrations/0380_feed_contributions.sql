-- News items agents propose for the person's information feed (lina#814).
-- memory.feed_contributions holds one row for each contributing agent and announcement, citing a page the agent read in
-- that turn and the exact passage it rests on. memory.feed_contribute is the only writer and checks the citation against
-- the stored page. Deleting the source or the span deletes the row. No existing row is changed.
-- Rollback:
--   DROP FUNCTION memory.feed_withdraw(bigint), memory.feed_owner_contributions(bigint, integer),
--       memory.feed_contribute(uuid, bigint, text, text, text, text, text, date, text, text);
--   DROP TABLE memory.feed_contributions;
--   DROP FUNCTION memory.feed_page_read(uuid, text, text), talk.web_page_read(uuid, bigint, bigint);
--   DROP FUNCTION memory.feed_outside(text), memory.feed_names(text), memory.feed_figures(text), memory.feed_plain(text);

CREATE TABLE memory.feed_contributions (
    contribution_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    -- The source's turn.
    turn_id uuid NOT NULL,
    source_id bigint NOT NULL REFERENCES memory.sources (source_id) ON DELETE CASCADE,
    span_id bigint NOT NULL REFERENCES memory.spans (span_id) ON DELETE CASCADE,
    link text NOT NULL CHECK (char_length(link) <= 2000),
    title text NOT NULL CHECK (btrim(title) <> '' AND char_length(title) <= 300),
    event text NOT NULL CHECK (btrim(event) <> '' AND char_length(event) <= 200),
    change text NOT NULL CHECK (change IN ('announced', 'changed', 'postponed', 'cancelled')),
    summary text NOT NULL CHECK (btrim(summary) <> '' AND char_length(summary) <= 1000),
    reason text NOT NULL CHECK (btrim(reason) <> '' AND char_length(reason) <= 500),
    -- When the event takes place. NULL: the passage names no day.
    event_on date,
    -- The source's own date, never the agent's word. NULL: unknown.
    published_on date,
    read_at timestamptz NOT NULL,
    -- What makes a repeat a repeat: the page's address, the event and the passage.
    announcement_key text NOT NULL CHECK (announcement_key ~ '^[0-9a-f]{64}$'),
    withdrawn_at timestamptz,
    withdrawn_by text CHECK (withdrawn_by IN ('agent', 'person')),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((withdrawn_at IS NULL) = (withdrawn_by IS NULL)),
    CONSTRAINT feed_contributions_once UNIQUE (agent_id, holder, announcement_key)
);
CREATE INDEX feed_contributions_source ON memory.feed_contributions (source_id);
CREATE INDEX feed_contributions_span ON memory.feed_contributions (span_id);
CREATE INDEX feed_contributions_listed ON memory.feed_contributions (holder, contribution_id) WHERE withdrawn_at IS NULL;

SELECT public.lina_apply_agent_rls('memory.feed_contributions');
SELECT public.lina_apply_holder_rls('memory.feed_contributions'::regclass);
-- A withdrawn row stays only so that a replay does not bring it back.
CREATE POLICY feed_contributions_standing ON memory.feed_contributions AS RESTRICTIVE FOR SELECT
    USING (withdrawn_at IS NULL);

REVOKE ALL ON memory.feed_contributions FROM PUBLIC, lina_app;
GRANT SELECT ON memory.feed_contributions TO lina_app;

-- Text as the support rule compares it: one width, case, quote style and space.
CREATE FUNCTION memory.feed_plain(body text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT btrim(regexp_replace(translate(lower(normalize(body, NFKC)), '‘’“”', '''''""'), '\s+', ' ', 'g'));
$$;

-- The numbers and dates of *body*. A day of a month is ~month-day~ and its month ~month-0~, whether it is written
-- 2027-03-05, 5 March, March 5th or 3월 5일; 55,000 is 55000. Other numbers stay as written, without leading zeros.
CREATE FUNCTION memory.feed_figures(body text) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    months constant text[] := ARRAY['jan(?:uary)?', 'feb(?:ruary)?', 'mar(?:ch)?', 'apr(?:il)?', 'may', 'june?',
        'july?', 'aug(?:ust)?', 'sep(?:t(?:ember)?)?', 'oct(?:ober)?', 'nov(?:ember)?', 'dec(?:ember)?'];
    t text := lower(normalize(body, NFKC));
    dated text;
BEGIN
    t := regexp_replace(t, '(\d),(?=\d{3}(?:\D|$))', '\1', 'g');
    t := regexp_replace(t, '(\d)(?:st|nd|rd|th)\M', '\1', 'g');
    t := regexp_replace(t, '(?<!\d)(\d{4})\s*[-./년年]\s*0?(\d{1,2})\s*[-./월月]\s*0?(\d{1,2})(?!\d)',
                        ' \1 ~\2-\3~ ~\2-0~ ', 'g');
    t := regexp_replace(t, '(?<!\d)0?(\d{1,2})\s*[월月]\s*0?(\d{1,2})\s*[일日]', ' ~\1-\2~ ~\1-0~ ', 'g');
    t := regexp_replace(t, '(?<!\d)0?(\d{1,2})\s*[월月](?![요曜])', ' ~\1-0~ ', 'g');
    FOR i IN 1..12 LOOP
        dated := ' ~' || i || '-\1~ ~' || i || '-0~ ';
        t := regexp_replace(t, '(?<![\d:.])0?(\d{1,2})\s+(?:of\s+)?' || months[i] || '\M\.?', dated, 'g');
        t := regexp_replace(t, '\m' || months[i] || '\M\.?\s+0?(\d{1,2})(?!\d|:\d)', dated, 'g');
        t := regexp_replace(t, '\m' || months[i] || '\M\.?,?\s+(\d{4})(?!\d)', ' ~' || i || '-0~ \1 ', 'g');
    END LOOP;
    RETURN coalesce((SELECT array_agg(DISTINCT regexp_replace(f.m[1], '^0+(?=\d)', ''))
                     FROM regexp_matches(t, '(~\d+-\d+~|\d+(?:[.:]\d+)*)', 'g') AS f(m)), '{}');
END $$;

-- The names *body* puts in quotation marks.
CREATE FUNCTION memory.feed_names(body text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(array_agg(DISTINCT n.name) FILTER (WHERE n.name <> ''), '{}')
    FROM regexp_matches(body, '“([^”]+)”|"([^"]+)"|‘([^’]+)’|「([^」]+)」|『([^』]+)』|《([^》]+)》|〈([^〉]+)〉|«([^»]+)»'
                              || '|(?:^|[\s(])''([^'']+)''', 'g') AS f(m)
    CROSS JOIN LATERAL (SELECT memory.feed_plain(array_to_string(f.m, '')) AS name) AS n;
$$;

-- Whether *address* is one page on a public host name. Addresses of this machine, of a private network and of a tailnet,
-- where LINA serves its own screens, are not outside.
CREATE FUNCTION memory.feed_outside(address text) RETURNS boolean
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(
        h.host LIKE '%.%'
            AND h.host !~ '(?:^|\.)(?:0x[0-9a-f]*|[0-9]+)$'
            AND h.host !~ '(?:^|\.)(?:localhost|local|localdomain|internal|intranet|lan|home|corp|home\.arpa|ts\.net)$',
        false)
    FROM (SELECT lower(rtrim(substring(address FROM
              '^[Hh][Tt][Tt][Pp][Ss]?://([^][/?#:@\s]+)(?::\d+)?(?:[/?#]\S*)?$'), '.')) AS host) AS h;
$$;

-- Whether the runtime's own web reader brought *p_source*, kept with *p_message*. An MCP answer is kept as a web page too,
-- at an address its caller wrote. A page `read` brings again in the turn stays with its first message.
CREATE FUNCTION talk.web_page_read(p_turn uuid, p_message bigint, p_source bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT FROM talk.messages AS m
        WHERE m.turn_id = p_turn AND m.role = 'tool' AND m.tool_name = 'read' AND m.forgotten_at IS NULL
            AND (m.message_id = p_message OR m.native -> 'repeated_sources' @> to_jsonb(p_source)));
$$;

-- The caller's source of *p_turn* at an address. Of several, one the web reader brought, then one that holds the
-- passage, then the latest.
CREATE FUNCTION memory.feed_page_read(p_turn uuid, p_page text, p_passage text) RETURNS bigint
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.source_id
    FROM memory.sources AS s
    WHERE s.turn_id = p_turn AND s.agent_id = public.lina_current_agent() AND s.holder = public.lina_current_person()
        AND rtrim(split_part(s.origin, '#', 1), '/') = rtrim(split_part(p_page, '#', 1), '/')
    ORDER BY talk.web_page_read(s.turn_id, s.message_id, s.source_id) DESC,
        coalesce(strpos(s.body, p_passage) > 0, false) DESC, s.source_id DESC
    LIMIT 1;
$$;

-- Records what the calling agent proposes from *p_source*, a page it read in *p_turn*. The outcome is added, repeated or
-- the reason of the refusal, which writes nothing; *detail* names what the page does not support. Without *p_link* the
-- link is the page's address.
CREATE FUNCTION memory.feed_contribute(
    p_turn uuid,
    p_source bigint,
    p_passage text,
    p_link text,
    p_title text,
    p_event text,
    p_change text,
    p_event_on date,
    p_summary text,
    p_reason text
) RETURNS TABLE (outcome text, contribution_id bigint, detail text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := public.lina_current_person();
    held record;
    v_link text;
    v_at integer;
    v_span bigint;
    v_key text;
    v_known text[];
    v_said text;
    v_missing text[];
    made record;
BEGIN
    IF v_agent IS NULL OR v_person IS NULL THEN
        RAISE EXCEPTION 'a contribution needs an agent and a person' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF char_length(btrim(p_passage)) BETWEEN 10 AND 2000 IS NOT TRUE
       OR char_length(p_passage) > 2000
       OR char_length(btrim(p_title)) BETWEEN 1 AND 300 IS NOT TRUE
       OR char_length(btrim(p_event)) BETWEEN 2 AND 200 IS NOT TRUE
       OR char_length(btrim(p_summary)) BETWEEN 1 AND 1000 IS NOT TRUE
       OR char_length(btrim(p_reason)) BETWEEN 1 AND 500 IS NOT TRUE
       OR char_length(p_link) > 2000
       OR p_change IN ('announced', 'changed', 'postponed', 'cancelled') IS NOT TRUE THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT s.* INTO held
    FROM memory.sources AS s
    WHERE s.source_id = p_source AND s.turn_id = p_turn AND s.agent_id = v_agent AND s.holder = v_person
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'unknown_source'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF held.kind <> 'web_page' OR NOT memory.feed_outside(held.origin) THEN
        RETURN QUERY SELECT 'not_outside'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF NOT memory.source_is_live(held.source_id) THEN
        RETURN QUERY SELECT 'source_gone'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF NOT talk.web_page_read(held.turn_id, held.message_id, held.source_id) THEN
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
    v_at := strpos(held.body, p_passage);
    IF v_at = 0 THEN
        RETURN QUERY SELECT 'passage_missing'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    v_link := coalesce(p_link, held.origin);
    IF NOT memory.feed_outside(v_link)
       OR (v_link <> held.origin
           AND held.body !~ (regexp_replace(v_link, '([][(){}.*+?^$|\\])', '\\\1', 'g') || '[.,]?(?:$|[]\s<>"'')])')) THEN
        RETURN QUERY SELECT 'unsupported_link'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF strpos(memory.feed_plain(held.body), memory.feed_plain(p_event)) = 0 THEN
        RETURN QUERY SELECT 'unsupported_event'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    v_known := memory.feed_figures(p_passage) || memory.feed_figures(p_event);
    IF p_event_on IS NOT NULL
       AND (('~' || extract(month FROM p_event_on) || '-' || extract(day FROM p_event_on) || '~') <> ALL (v_known)
            OR held.body !~ ('(?:^|\D)' || extract(year FROM p_event_on) || '(?:\D|$)')) THEN
        RETURN QUERY SELECT 'unsupported_event_date'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    v_said := p_title || E'\n' || p_summary;
    SELECT array_agg(m.missing ORDER BY m.missing) INTO v_missing
    FROM (
        SELECT CASE WHEN f.figure LIKE '~%-0~' THEN 'month ' || split_part(btrim(f.figure, '~'), '-', 1)
                    ELSE btrim(f.figure, '~') END AS missing
        FROM unnest(memory.feed_figures(v_said)) AS f(figure)
        WHERE f.figure <> ALL (v_known)
        UNION
        SELECT n.name
        FROM unnest(memory.feed_names(v_said)) AS n(name)
        WHERE strpos(memory.feed_plain(p_passage), n.name) = 0 AND strpos(memory.feed_plain(p_event), n.name) = 0
    ) AS m;
    IF v_missing IS NOT NULL THEN
        RETURN QUERY SELECT 'unsupported_text'::text, NULL::bigint, array_to_string(v_missing, ', ');
        RETURN;
    END IF;

    v_key := encode(sha256(convert_to(jsonb_build_array(held.origin, memory.feed_plain(p_event),
                                                        memory.feed_plain(p_passage))::text, 'UTF8')), 'hex');
    v_span := memory.add_span(held.source_id, v_at - 1, v_at - 1 + char_length(p_passage));
    IF v_span IS NULL THEN
        RETURN QUERY SELECT 'passage_forgotten'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    INSERT INTO memory.feed_contributions AS f (agent_id, holder, turn_id, source_id, span_id, link, title, event, change,
                                                summary, reason, event_on, published_on, read_at, announcement_key)
    VALUES (v_agent, v_person, held.turn_id, held.source_id, v_span, v_link, btrim(p_title), btrim(p_event), p_change,
            btrim(p_summary), btrim(p_reason), p_event_on, held.published_on, held.read_at, v_key)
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

-- The standing contributions of every agent that the person may read, newest first, with their passages. It refuses an
-- agent scope: an agent reads its own rows from the table.
CREATE FUNCTION memory.feed_owner_contributions(p_before bigint, p_limit integer)
    RETURNS TABLE (contribution_id bigint, agent_id text, holder text, turn_id uuid, source_id bigint, span_id bigint,
                   passage text, link text, title text, event text, change text, summary text, reason text,
                   event_on date, published_on date, read_at timestamptz, created_at timestamptz)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'an agent may not list the contributions of every agent' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN QUERY
    SELECT f.contribution_id, f.agent_id, f.holder, f.turn_id, f.source_id, f.span_id, checked.text, f.link, f.title,
        f.event, f.change, f.summary, f.reason, f.event_on, f.published_on, f.read_at, f.created_at
    FROM memory.feed_contributions AS f
    CROSS JOIN LATERAL memory.read_span(f.span_id) AS checked
    WHERE f.holder = ANY (public.lina_current_holders())
        AND f.withdrawn_at IS NULL
        AND (p_before IS NULL OR f.contribution_id < p_before)
        AND checked.state = 'ok'
    ORDER BY f.contribution_id DESC
    LIMIT p_limit;
END $$;

-- Takes one contribution back: an agent its own, the person outside an agent scope any of theirs. It stays taken back
-- when the agent proposes it again.
CREATE FUNCTION memory.feed_withdraw(p_contribution bigint) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    UPDATE memory.feed_contributions AS f
    SET withdrawn_at = now(), withdrawn_by = CASE WHEN v_agent IS NULL THEN 'person' ELSE 'agent' END
    WHERE f.contribution_id = p_contribution
        AND f.withdrawn_at IS NULL
        AND f.holder = public.lina_current_person()
        AND (v_agent IS NULL OR f.agent_id = v_agent);
    RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION memory.feed_plain(text), memory.feed_figures(text), memory.feed_names(text),
    memory.feed_outside(text), talk.web_page_read(uuid, bigint, bigint), memory.feed_page_read(uuid, text, text),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, date, text, text),
    memory.feed_owner_contributions(bigint, integer), memory.feed_withdraw(bigint) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_page_read(uuid, text, text),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, date, text, text),
    memory.feed_owner_contributions(bigint, integer), memory.feed_withdraw(bigint) TO lina_app;
