-- News items agents propose for the person's information feed (lina#814).
-- memory.feed_contributions holds one row for each contributing agent and announcement, citing a page the agent read in
-- that turn and the exact passage it rests on. memory.feed_contribute is the only writer and checks the citation against
-- the stored page. Deleting the source or the span deletes the row. No existing row is changed.
-- Rollback:
--   DROP TRIGGER withdraw_unread_contributions ON talk.messages;
--   DROP FUNCTION memory.withdraw_unread_contributions();
--   DROP FUNCTION memory.feed_withdraw(bigint), memory.feed_owner_contributions(bigint, integer),
--       memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text);
--   DROP TABLE memory.feed_contributions;
--   DROP FUNCTION memory.feed_pages_read(uuid, text), memory.feed_page_addresses(uuid, bigint);
--   DROP FUNCTION talk.web_page_read(uuid, bigint, bigint);
--   DROP FUNCTION memory.feed_under_heading(text, integer[], text), memory.feed_places(text, text),
--       memory.feed_names(text), memory.feed_figures(text), memory.feed_plain(text);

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

-- Text as the support rule compares it: one width, case, quote style and space, without the characters nobody sees: the
-- soft hyphen, Hangul fillers, the braille blank, zero width spaces, joiners and direction marks.
CREATE FUNCTION memory.feed_plain(body text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT btrim(regexp_replace(translate(lower(normalize(body, NFKC)),
        E'‘’“”\u00ad\u115f\u1160\u200b\u200c\u200d\u200e\u200f\u2060\u2800\ufeff', '''''""'), '\s+', ' ', 'g'));
$$;

-- The numbers, dates and times of *body*. A day of a month is ~month-day~ and its month ~month-0~, whether it is written
-- 2027-03-05, 5 March, March 5th or 3월 5일, and a range of days on one line gives its first and last. A number that may
-- also be a price, a count or a length is no day and stays a number: "March 5 - 20% off", "3월 5일부터 3일 동안". A year
-- written with a date is also ~month-0-year~. 7 pm and 오후 7시 are 19:00, noon is 12:00 and 55,000 is 55000. Other
-- numbers stay as written, without leading zeros.
CREATE FUNCTION memory.feed_figures(body text) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    months constant text[] := ARRAY['jan(?:uary)?', 'feb(?:ruary)?', 'mar(?:ch)?', 'apr(?:il)?', 'may', 'june?',
        'july?', 'aug(?:ust)?', 'sep(?:t(?:ember)?)?', 'oct(?:ober)?', 'nov(?:ember)?', 'dec(?:ember)?'];
    -- "5-7" and "5 to 7" join days. "5 - 7" may only separate, so more must show that it joins.
    joined constant text := '(?:[-–—~〜]|[ \t]+(?:to|through)[ \t]+)';
    spaced constant text := '[ \t]*[-–—~〜][ \t]*';
    -- What may follow the last day of a range: the end of the statement or a year and, after a joined one, also a
    -- further mark or a word that no counted thing begins with.
    ended constant text := '$|\n|[;!?)]|\.(?!\d)|(?:,[ \t]*|[ \t])(?:19|20)\d{2}(?!\d)';
    the_end constant text := '(?=[ \t]*(?:' || ended || '))';
    no_unit constant text := '(?![ \t]+at[ \t]+night\M)(?=[ \t]*(?:'
        || ended || '|[,:](?!\d)|[(|*_"''’”»~]|[ \t][-–—]|(?:at|on|from|with|is|are|was|were|will)\M))';
    weekday constant text := '(?:[ \t]*\([^)\n]{1,4}\))?';
    -- In Korean ~ joins with or without spaces.
    tilde constant text := '(?:[ \t]*[~〜][ \t]*|[-–—])';
    korean_day constant text := '(?<!\d)0?(\d{1,2})[ \t]*[월月][ \t]*0?(\d{1,2})[ \t]*[일日]?' || weekday;
    korean_last constant text := '0?(\d{1,2})[ \t]*[일日]';
    korean_range constant text := ' ~\1-0~ ~\1-\2~ ~\1-\2<\3~ ';
    full_date constant text := '(?<!\d)(\d{4})[ \t]*([./-])[ \t]*(\d{1,2})[ \t]*\2[ \t]*(\d{1,2})\.?' || weekday;
    -- The last day of a range that names its month: no share, price or measure, as in 3.7% and 3.7 km.
    short_date constant text := '0?([1-9]|1[0-2])[ \t]*\2[ \t]*0?([1-9]|[12]\d|3[01])(?!\d)';
    no_measure constant text := '(?![ \t]*(?:[%‰°$€£₩a-z]|퍼센트|킬로)|[만억배점도원명개시])';
    -- ~1-0-2027<12~ is the year of a last day in January after a first day in December: not 2027.
    date_range constant text := '\1.\3.\4 ~ ~\5-\6~ ~\5-0~ ~\5-0-\1<\3~ ';
    -- The year after a date. A wrong year is worse than a refused day, so it is a count only where a sign or a Korean
    -- counter says so: "3월 5일 2000명", but not "March 5, 2000 seats" or "5 March 2026 개막".
    a_year constant text := '((?:19|20)\d{2})(?![\d%‰°€£₩]'
        || '|(?!대만)(?:여[ \t]*)?[명원석개장대](?:[을를이가은에의만씩]|까지|으로)?(?![가-힣])'
        || '|[ \t]+(?:명[을이은]?|원)(?![가-힣]))';
    t text := lower(normalize(body, NFKC));
    dated text;
BEGIN
    t := regexp_replace(t, '(\d),(?=\d{3}(?:\D|$))', '\1', 'g');
    t := regexp_replace(t, '(\d)(?:st|nd|rd|th)\M', '\1', 'g');

    -- A time becomes ~p7:30~, with a or p for the half of the day, or ~h19:30~.
    t := regexp_replace(t, '(?<![\d:.])0?(1[0-2]|[1-9])(?::([0-5]\d))?\s*([ap])(?:m|\.m\.?)(?!\w)', ' ~\3\1:\2~ ', 'g');
    t := regexp_replace(t, '(오[전후]\s*0?(?:1[0-2]|[1-9])|(?<!\d)(?:1[3-9]|2[0-3]))\s*시\s*반'
                           || '(?=$|[^가-힣]|에|부터|까지|쯤|이다|이고|이며|입니다|정도)', '\1시 30분', 'g');
    t := regexp_replace(t, '오전\s*0?(1[0-2]|[1-9])(?::([0-5]\d)|\s*시(?!간)(?:\s*([0-5]?\d)\s*분)?)',
                        ' ~a\1:\2\3~ ', 'g');
    t := regexp_replace(t, '오후\s*0?(1[0-2]|[1-9])(?::([0-5]\d)|\s*시(?!간)(?:\s*([0-5]?\d)\s*분)?)',
                        ' ~p\1:\2\3~ ', 'g');
    t := regexp_replace(t, '(?<!\d)(1[3-9]|2[0-3])\s*시(?!간)(?:\s*([0-5]?\d)\s*분)?', ' ~h\1:\2~ ', 'g');
    t := regexp_replace(t, '\mnoon\M|정오', ' 12:00 ', 'g');
    t := regexp_replace(t, '\mmidnight\M|자정', ' 0:00 ', 'g');

    -- A range gives its last day the month, and the year, that its first day names. ~3-5<7~ is the last day of March 5-7
    -- and ~3-5>7~ the first of 5-7 March, if the two are in order.
    t := regexp_replace(t, korean_day || '[ \t]*부터[ \t]*' || korean_last || weekday || '[ \t]*까지', korean_range, 'g');
    t := regexp_replace(t, korean_day || tilde || korean_last
                           || '(?![ \t]*(?:[간間내후뒤전째차권남]|동안|이내|이상|이하|미만|안에|만에|짜리))', korean_range, 'g');
    t := regexp_replace(t, korean_day || spaced || korean_last || weekday || '(?:[ \t]*까지|' || the_end || ')',
                        korean_range, 'g');
    t := regexp_replace(t, full_date || '[ \t]*부터[ \t]*' || short_date || '\.?' || weekday || '[ \t]*까지',
                        date_range, 'g');
    -- In 2027-03-05-10-30 the third hyphen is no sign of a range.
    t := regexp_replace(t, full_date || '(?:[ \t]*[~〜][ \t]*|[–—]|(?<!-[ \t]*\d{1,2})-)' || short_date || no_measure,
                        date_range, 'g');

    t := regexp_replace(t, '(?<!\d)(\d{4})\s*[-./년年]\s*0?(\d{1,2})\s*[-./월月]\s*0?(\d{1,2})(?!\d)',
                        ' \1 ~\2-\3~ ~\2-0~ ~\2-0-\1~ ', 'g');
    t := regexp_replace(t, '(?<!\d)0?(\d{1,2})\s*[월月]\s*0?(\d{1,2})\s*[일日]', ' ~\1-\2~ ~\1-0~ ', 'g');
    t := regexp_replace(t, '(?<!\d)0?(\d{1,2})\s*[월月](?![요曜])', ' ~\1-0~ ', 'g');
    FOR i IN 1..12 LOOP
        dated := ' ~' || i || '-\1~ ~' || i || '-\1<\2~ ~' || i || '-0~ ';
        t := regexp_replace(t, '\m' || months[i] || '\M\.?[ \t]+0?(\d{1,2})' || joined || '0?(\d{1,2})' || no_unit,
                            dated, 'g');
        t := regexp_replace(t, '\m' || months[i] || '\M\.?[ \t]+0?(\d{1,2})' || spaced || '0?(\d{1,2})' || the_end,
                            dated, 'g');
        t := regexp_replace(t, '(?<![\d:.~/-])0?(\d{1,2})' || joined || '0?(\d{1,2})[ \t]+(?:of[ \t]+)?' || months[i]
                               || '\M\.?(?![ \t]+\d{1,2}(?!\d))',
                            ' ~' || i || '-\1>\2~ ~' || i || '-\2~ ~' || i || '-0~ ', 'g');
        dated := ' ~' || i || '-\1~ ~' || i || '-0~ ';
        t := regexp_replace(t, '(?<![\d:.])0?(\d{1,2})\s+(?:of\s+)?' || months[i] || '\M\.?', dated, 'g');
        t := regexp_replace(t, '\m' || months[i] || '\M\.?\s+0?(\d{1,2})(?!\d|:\d)', dated, 'g');
        t := regexp_replace(t, '\m' || months[i] || '\M\.?,?\s+(\d{4})(?!\d)', ' ~' || i || '-0~ \1 ', 'g');
    END LOOP;
    t := regexp_replace(t, '~(\d+)-0~\s*,?\s*' || a_year, '~\1-0~ \2 ~\1-0-\2~', 'g');
    t := regexp_replace(t, '(?<!\d)(\d{4})\s*[년年]\s*~(\d+)-0~', '\1 ~\2-0~ ~\2-0-\1~', 'g');

    RETURN coalesce((
        SELECT array_agg(DISTINCT CASE
            WHEN f.m[5] IS NOT NULL THEN
                CASE WHEN f.m[6]::integer < f.m[8]::integer AND f.m[8]::integer <= 31
                     THEN '~' || f.m[5] || '-' || r.day || '~' ELSE r.day END
            WHEN f.m[9] IS NOT NULL THEN '~' || f.m[9] || '-0-'
                || CASE WHEN f.m[9]::integer < f.m[11]::integer THEN '0' ELSE f.m[10] END || '~'
            WHEN f.m[2] IS NULL THEN regexp_replace(f.m[1], '^0+(?=\d)', '')
            ELSE CASE f.m[2] WHEN 'h' THEN f.m[3]::integer WHEN 'p' THEN f.m[3]::integer % 12 + 12
                             ELSE f.m[3]::integer % 12 END || ':' || lpad(f.m[4], 2, '0') END)
        FROM regexp_matches(t, '(~\d+-\d+(?:-\d+)?~|~([aph])(\d{1,2}):(\d{0,2})~|~(\d{1,2})-(\d{1,2})([<>])(\d{1,2})~'
                               || '|~(\d{1,2})-0-(\d{4})<(\d{1,2})~|\d+(?:[.:]\d+)*)', 'g') AS f(m)
        CROSS JOIN LATERAL (SELECT CASE f.m[7] WHEN '<' THEN f.m[8] ELSE f.m[6] END AS day) AS r), '{}');
END $$;

-- The names *body* puts in quotation marks.
CREATE FUNCTION memory.feed_names(body text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(array_agg(DISTINCT n.name) FILTER (WHERE n.name <> ''), '{}')
    FROM regexp_matches(body, '“([^”]+)”|"([^"]+)"|‘([^’]+)’|「([^」]+)」|『([^』]+)』|《([^》]+)》|〈([^〉]+)〉|«([^»]+)»'
                              || '|(?:^|[\s(])''([^'']+)''', 'g') AS f(m)
    CROSS JOIN LATERAL (SELECT memory.feed_plain(array_to_string(f.m, '')) AS name) AS n;
$$;

-- Where *passage* stands in *body* without starting or ending inside a number, as "55" does in "55,000", or inside a word
-- of Latin letters, as "may 5" does in "dismay 5".
CREATE FUNCTION memory.feed_places(body text, passage text) RETURNS integer[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    WITH parts AS (
        -- What stands between the places, with the passage before it, so that one pass finds them all.
        SELECT p.n, p.part, lead(p.part) OVER by_place AS next_part,
            sum(char_length(p.part) + char_length(passage)) OVER by_place - char_length(passage) + 1 AS place
        FROM string_to_table(body, passage) WITH ORDINALITY AS p(part, n)
        WINDOW by_place AS (ORDER BY p.n)
    )
    SELECT coalesce(array_agg(p.place::integer ORDER BY p.n), '{}')
    FROM parts AS p
    WHERE p.next_part IS NOT NULL
        AND right(p.part, 1) || left(passage, 1) !~ '[A-Za-z\u00c0-\u024f]{2}'
        AND right(passage, 1) || left(p.next_part, 1) !~ '[A-Za-z\u00c0-\u024f]{2}'
        AND right(p.part, 2) || E'\n' || left(passage, 2) !~ '\d(?:\n|[.,:]\n|\n[.,:])\d'
        AND right(passage, 2) || E'\n' || left(p.next_part, 2) !~ '\d(?:\n|[.,:]\n|\n[.,:])\d';
$$;

-- The first of *places* in *body* under a heading that names *event*. A heading holds from its own line to the next one of
-- its level or a higher one. It reads the page once: its cost must not grow with headings times places.
CREATE FUNCTION memory.feed_under_heading(body text, places integer[], event text) RETURNS integer
    LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    wanted constant text := memory.feed_plain(event);
    -- The level of the highest heading that holds and names the event. 7: none. Those below it end no later.
    named integer := 7;
    mark record;
BEGIN
    FOR mark IN
        WITH lines AS (
            SELECT t.line,
                sum(char_length(t.line) + 1) OVER (ORDER BY t.n ROWS UNBOUNDED PRECEDING) - char_length(t.line) AS place
            FROM string_to_table(body, E'\n') WITH ORDINALITY AS t(line, n)
        ), marks AS (
            SELECT l.place, char_length(ltrim(l.line)) - char_length(ltrim(ltrim(l.line), '#')) AS level,
                ltrim(ltrim(l.line), '#') AS words
            FROM lines AS l
            WHERE l.line ~ '^ {0,3}#{1,6}[ \t]+.'
            UNION ALL
            SELECT p.place, NULL, NULL FROM unnest(places) AS p(place)
        )
        SELECT m.place, m.level, m.words
        FROM (SELECT k.*, lead(k.level) OVER (ORDER BY k.place, k.level) AS next_level FROM marks AS k) AS m
        -- A heading that the next one ends at once holds nothing.
        WHERE (m.level >= m.next_level) IS NOT TRUE
        ORDER BY m.place, m.level
    LOOP
        IF mark.level <= named THEN
            named := CASE WHEN strpos(memory.feed_plain(mark.words), wanted) > 0 THEN mark.level ELSE 7 END;
        ELSIF mark.level IS NULL AND named < 7 THEN
            RETURN mark.place;
        END IF;
    END LOOP;
    RETURN NULL;
END $$;

-- What is known of *p_source*, kept with *p_message*: whether that message stands, whether the runtime's own web reader
-- brought the page, and the address it was at if a redirect led there. An MCP answer is kept as a web page too, at an
-- address its caller wrote. A page `read` brings again in the turn stays with its first message.
CREATE FUNCTION talk.web_page_read(p_turn uuid, p_message bigint, p_source bigint)
    RETURNS TABLE (standing boolean, vouched boolean, landed text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(bool_or(m.message_id = p_message), false), coalesce(bool_or(m.tool_name = 'read'), false),
        max(m.native #>> '{found,pages,0,url}') FILTER (WHERE m.tool_name = 'read')
    FROM talk.messages AS m
    WHERE m.turn_id = p_turn AND m.role = 'tool' AND m.forgotten_at IS NULL
        AND (m.message_id = p_message
             OR (m.tool_name = 'read' AND m.native -> 'repeated_sources' @> to_jsonb(p_source)));
$$;

-- The caller's sources of *p_turn*, each with the address asked for and the one a redirect led to, for the core to find a
-- page among. Those the web reader brought come first, then those that hold the passage, then the latest.
CREATE FUNCTION memory.feed_pages_read(p_turn uuid, p_passage text)
    RETURNS TABLE (source_id bigint, asked text, landed text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.source_id, s.origin, r.landed
    FROM memory.sources AS s
    CROSS JOIN LATERAL talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r
    WHERE s.turn_id = p_turn AND s.agent_id = public.lina_current_agent() AND s.holder = public.lina_current_person()
    ORDER BY r.vouched DESC, coalesce(strpos(s.body, p_passage) > 0, false) DESC, s.source_id DESC;
$$;

-- The address the caller's source of *p_turn* was asked for at, and the one a redirect led to. The core parses both and
-- refuses a host of this machine or its private network before it calls memory.feed_contribute.
CREATE FUNCTION memory.feed_page_addresses(p_turn uuid, p_source bigint) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT array_remove(ARRAY[s.origin, r.landed], NULL)
    FROM memory.sources AS s
    CROSS JOIN LATERAL talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r
    WHERE s.source_id = p_source AND s.turn_id = p_turn AND s.agent_id = public.lina_current_agent()
        AND s.holder = public.lina_current_person();
$$;

-- Records what the calling agent proposes from *p_source*, a page it read in *p_turn*. The outcome is added, repeated or
-- the reason of the refusal, which writes nothing; *detail* names what the page does not support. *p_address* is the page's
-- address in the core's one form of it and tells a repeat from a new item. Without *p_link* the link is the page's address
-- as it was read.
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
    p_reason text
) RETURNS TABLE (outcome text, contribution_id bigint, detail text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := public.lina_current_person();
    held record;
    page record;
    v_link text;
    v_places integer[];
    v_at integer;
    v_span bigint;
    v_key text;
    -- How much of the page after the passage shows what a number at its end means.
    beyond constant integer := 40;
    v_beyond text[];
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
    IF strpos(held.body, p_passage) = 0 THEN
        RETURN QUERY SELECT 'passage_missing'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    v_places := memory.feed_places(held.body, p_passage);
    IF cardinality(v_places) = 0 THEN
        RETURN QUERY SELECT 'passage_cut'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    v_link := coalesce(p_link, held.origin);
    IF v_link <> held.origin
       AND held.body !~ (regexp_replace(v_link, '([][(){}.*+?^$|\\])', '\\\1', 'g') || '[.,]?(?:$|[]\s<>"'')])') THEN
        RETURN QUERY SELECT 'unsupported_link'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF strpos(memory.feed_plain(p_passage), memory.feed_plain(p_event)) > 0 THEN
        v_at := v_places[1];
    ELSE
        v_at := memory.feed_under_heading(held.body, v_places, p_event);
        IF v_at IS NULL THEN
            RETURN QUERY SELECT 'unsupported_event'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;
    END IF;

    -- A day must also be one with the text after the passage: "March 5 - 20" may be cut from "March 5 - 20% off". The text
    -- before it stays out: "Updated March 2" on the line above "March 5" would take the month for its own day.
    v_beyond := memory.feed_figures(substr(held.body, v_at, char_length(p_passage) + beyond));
    -- "7 pm" also supports a plain "7".
    v_known := ARRAY(
        SELECT k.figure FROM unnest(memory.feed_figures(p_passage)) AS k(figure)
        WHERE k.figure !~ '^~\d+-[1-9]' OR k.figure = ANY (v_beyond)
    ) || ARRAY(
        SELECT regexp_replace(c.clock, '^0(?=\d)', '')
        FROM regexp_matches(memory.feed_plain(p_passage),
            '(\d{1,2}(?::\d{2})?)\s*[ap]\.?m|오[전후]\s*(\d{1,2}(?::\d{2})?)(?:\s*시\s*(\d{1,2})\s*분)?', 'g') AS h(m)
        CROSS JOIN LATERAL unnest(h.m) AS c(clock)
        WHERE c.clock IS NOT NULL);
    IF p_event_on IS NOT NULL
       AND (('~' || extract(month FROM p_event_on) || '-' || extract(day FROM p_event_on) || '~') <> ALL (v_known)
            OR held.body !~ ('(?:^|\D)' || extract(year FROM p_event_on) || '(?:\D|$)')
            -- The passage gives this month another year.
            OR ('~' || extract(month FROM p_event_on) || '-0-' || extract(year FROM p_event_on) || '~' <> ALL (v_known)
                AND EXISTS (SELECT FROM unnest(v_known) AS k(dated)
                            WHERE starts_with(k.dated, '~' || extract(month FROM p_event_on) || '-0-')))) THEN
        RETURN QUERY SELECT 'unsupported_event_date'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    v_said := p_title || E'\n' || p_summary;
    v_figures := memory.feed_figures(v_said);
    SELECT array_agg(m.missing ORDER BY m.missing) INTO v_missing
    FROM (
        SELECT CASE WHEN f.figure LIKE '~%-0~' THEN 'month ' || split_part(btrim(f.figure, '~'), '-', 1)
                    WHEN f.figure ~ '^~\d+-0-' THEN split_part(btrim(f.figure, '~'), '-', 3)
                    ELSE btrim(f.figure, '~') END AS missing
        FROM unnest(v_figures) AS f(figure)
        WHERE f.figure <> ALL (v_known)
            -- A month with a year is missing only where the passage gives the month another one.
            AND (f.figure !~ '^~\d+-0-'
                 OR EXISTS (SELECT FROM unnest(v_known) AS k(dated)
                            WHERE starts_with(k.dated, substring(f.figure FROM '^~\d+-0-'))))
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

    v_key := encode(sha256(convert_to(jsonb_build_array(p_address, memory.feed_plain(p_event),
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

-- Forgetting a `read` message removes what rested on it alone: a page an MCP answer brought first stays with that answer.
CREATE FUNCTION memory.withdraw_unread_contributions() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Waits for a proposal under way, so that the DELETE sees its row. The core lets one forgetting run at a time
    -- (core/src/memory/forget.rs), so two of them do not deadlock here. One can with a `read` that is just being kept and
    -- repeats a page (core/src/talk/run.rs): the forgetting then fails with 40P01, changes nothing and can be repeated.
    PERFORM FROM memory.sources AS s
    WHERE s.turn_id = OLD.turn_id AND OLD.native -> 'repeated_sources' @> to_jsonb(s.source_id)
    ORDER BY s.source_id
    FOR UPDATE;
    DELETE FROM memory.feed_contributions AS f
    USING memory.sources AS s
    WHERE s.source_id = f.source_id AND s.turn_id = OLD.turn_id
        AND NOT (SELECT r.vouched FROM talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r);
    RETURN NULL;
END $$;
CREATE TRIGGER withdraw_unread_contributions AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL AND OLD.native ? 'repeated_sources')
    EXECUTE FUNCTION memory.withdraw_unread_contributions();

REVOKE ALL ON FUNCTION memory.feed_plain(text), memory.feed_figures(text), memory.feed_names(text),
    memory.feed_places(text, text), memory.feed_under_heading(text, integer[], text),
    talk.web_page_read(uuid, bigint, bigint),
    memory.feed_pages_read(uuid, text), memory.feed_page_addresses(uuid, bigint),
    memory.withdraw_unread_contributions(),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text),
    memory.feed_owner_contributions(bigint, integer), memory.feed_withdraw(bigint) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_pages_read(uuid, text), memory.feed_page_addresses(uuid, bigint),
    memory.feed_contribute(uuid, bigint, text, text, text, text, text, text, date, text, text),
    memory.feed_owner_contributions(bigint, integer), memory.feed_withdraw(bigint) TO lina_app;
