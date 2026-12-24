-- Cards of the information feed (lina#818): one announcement and its change, from every report of it that a person may
-- read. feed_contributions.card is a key made of what the report itself says and of nothing else. Reports with one key
-- are one card, and memory.feed_card_items puts keys together at read time, among the reports this reader may read
-- (memory.feed_same_report). It decides from the whole set, never from the order of arrival. Existing rows get their key here; no other value changes. A person corrects a grouping with
-- a recorded join or split, which holds for that person only and changes no contribution.
-- memory.feed_target_state is that of 0402, except that an item is a card. So is memory.feed_feedback_add, except that a
-- signal given again on an item covers what its card has since got.
-- Rollback, after memory.feed_target_state and memory.feed_feedback_add got their bodies of 0402 back:
--   DROP TRIGGER feed_feedback_parts ON memory.feed_feedback;
--   DROP TRIGGER feed_contributions_read ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_forget_read ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_figures ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_placed ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_signals ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_pages ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_card ON memory.feed_contributions;
--   DROP FUNCTION memory.feed_card_undo(uuid, bigint), memory.feed_card_split(uuid, text, bigint[]),
--       memory.feed_card_join(uuid, text, text), memory.keep_signal_parts(), memory.extend_signal_parts(),
--       memory.feed_cover_card(bigint, text, text), memory.feed_read_again(bigint, bigint),
--       memory.feed_news(memory.feed_contributions, bigint[], timestamptz),
--       memory.feed_cards(text, bigint, integer, boolean), memory.feed_card_of(text),
--       memory.feed_card_items(text, boolean),
--       memory.feed_same_report(memory.feed_contributions, memory.feed_contributions),
--       memory.feed_same_quote(memory.feed_contributions, memory.feed_contributions),
--       memory.feed_on_page(text[], memory.feed_contributions), memory.keep_page_figures(),
--       memory.feed_figures_of_page(text), memory.feed_quote(memory.feed_contributions),
--       memory.feed_fewer_figures(text[], text[]), memory.feed_corrections(), memory.feed_label(bigint, text[], text);
--   DROP TABLE memory.feed_page_figures, memory.feed_signal_parts, memory.feed_card_corrections, memory.feed_item_labels;
--   ALTER TABLE memory.feed_contributions DROP COLUMN card, DROP COLUMN card_event, DROP COLUMN card_edition,
--       DROP COLUMN card_figures, DROP COLUMN card_states, DROP COLUMN card_words,
--       DROP COLUMN card_pages, DROP COLUMN card_read_at, DROP COLUMN card_source;
--   DROP FUNCTION memory.forget_card_read(), memory.set_feed_card(), memory.set_feed_card_pages(), memory.feed_minor_edit_in_place(),
--       memory.feed_card_facts(text, text, date, text, timestamptz), memory.feed_prices(text), memory.feed_states(text, text),
--       memory.feed_event_name(text);

-- An event's name as reports of it are matched: without quotation marks, "the" before it and a year that stands alone.
CREATE FUNCTION memory.feed_event_name(event text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(nullif(regexp_replace(btrim(regexp_replace(regexp_replace(
            translate(memory.feed_plain(event), '"「」『』《》〈〉«»', ''),
            '(?:^|\s)(?:19|20)\d{2}년?(?=\s|$)', ' ', 'g'), '\s+', ' ', 'g'), ' .,:;'''), '^the ', ''), ''),
        memory.feed_plain(event));
$$;

-- What a passage says of the event beside its figures. Figures cannot tell "opens" from "is sold out", so a report that
-- states another of these is not the same announcement, whatever its agent calls the change. Provisional, and the only
-- place they are listed. They only ever keep reports apart. A word in the event's own name (memory.feed_event_name) states
-- nothing, nor does one that is denied, as in "not cancelled" or 취소되지 않았다. 연기 alone is also smoke or acting.
CREATE FUNCTION memory.feed_states(passage text, event_name text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    WITH said AS MATERIALIZED (
        SELECT regexp_replace(replace(memory.feed_plain(passage), event_name, ' '),
            '\m(?:not|never|\w+n''t)\s+(?:(?:yet|have|to|be|been|being)\s+)*(?:cancel(?:l?ed|l?ing)?|call(?:ed|ing)? off'
            || '|postponed?|sold[ -]?out)\M|\mno cancell?ations?\M'
            || '|(?:취소|무산|연기|매진)(?:[가이은는을를]\s*)?(?:되|하)지[는도]?\s*않', ' ', 'g') AS words
    )
    SELECT ARRAY(
        SELECT s.state
        FROM (VALUES
            ('cancelled', '\mcancel(?:l?ed|l?ing|lations?|s)?\M|\mcall(?:ed|s|ing)? off\M|취소|무산(?!소)'),
            ('free', '\mfree\M|무료'),
            ('postponed', '\mpostpone(?:d|s|ment)?\M|\mrescheduled\M|연기(?:된|됐|되|돼|됩|될|됨|한|했|하|합|할|함)'
                || '|(?:잠정|무기한|전격)\s*연기|연기[를가]?\s*(?:안내|공지|결정)'),
            ('reinstated', '\mreinstated?\M|\mback on\M|재개'),
            ('sold out', '\msold[ -]?out\M|매진')) AS s(state, words)
        WHERE said.words ~ s.words)
    FROM said;
$$;

-- The amounts of money and the numbers with a Korean unit in *passage*, for memory.feed_figures reads both 5만원 and 5천원
-- as 5, and both $20 and €20 as 20.
CREATE FUNCTION memory.feed_prices(passage text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(array_agg(DISTINCT p.price), '{}')
    FROM regexp_matches(regexp_replace(memory.feed_plain(passage), '(\d),(?=\d{3}(?:\D|$))', '\1', 'g'),
        '([$€£¥₩]?)\s*(\d+(?:\.\d+)?)\s*(백만|천만|[천만억])?\s*(원|won\M|krw\M|달러|dollars?\M|usd\M|유로|euros?\M|eur\M|€'
        || '|파운드|pounds?\M|gbp\M|엔|yen\M|jpy\M)?', 'g') AS f(m)
    CROSS JOIN LATERAL (
        SELECT CASE WHEN f.m[1] = '₩' OR f.m[4] IN ('원', 'won', 'krw') THEN ' won'
                    WHEN f.m[1] = '$' OR f.m[4] ~ '^(?:달러|dollar|usd)' THEN ' dollars'
                    WHEN f.m[1] = '€' OR f.m[4] ~ '^(?:유로|eur|€)' THEN ' euros'
                    WHEN f.m[1] = '£' OR f.m[4] ~ '^(?:파운드|pound|gbp)' THEN ' pounds'
                    WHEN f.m[1] = '¥' OR f.m[4] ~ '^(?:엔|yen|jpy)' THEN ' yen' ELSE '' END AS currency
    ) AS c
    CROSS JOIN LATERAL (SELECT f.m[2] || coalesce(f.m[3], '') || c.currency AS price) AS p
    WHERE f.m[3] IS NOT NULL OR c.currency <> '';
$$;

-- What a report says, as cards compare it. *event* is the event's name. *edition* tells an event from its next one: the
-- year in its name, else of its day, else the first year the passage gives a date, else that of the read. *figures* are
-- the dates, times, numbers and prices the passage gives beside them, and *states* what memory.feed_states finds. *card*
-- is the key of all that, the change and the words, so a page's new words have a key of their own.
CREATE FUNCTION memory.feed_card_facts(p_event text, p_change text, p_event_on date, p_passage text, p_read_at timestamptz)
    RETURNS TABLE (card text, event text, edition text, figures text[], states text[], words text)
    LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    -- Materialized: reading the figures is slow, and an inlined query would read them again for each figure.
    WITH said AS MATERIALIZED (
        SELECT memory.feed_figures(p_passage) AS figures, memory.feed_figures(p_event) AS named,
            substring(memory.feed_plain(p_event) FROM '(?:^|\s)((?:19|20)\d{2})년?(?=\s|$)') AS named_year,
            extract(year FROM p_event_on)::text AS event_year,
            '~' || extract(month FROM p_event_on) || '-' || extract(day FROM p_event_on) || '~' AS event_day
    ), facts AS MATERIALIZED (
        SELECT memory.feed_event_name(p_event) AS event, e.edition, memory.feed_states(p_passage, memory.feed_event_name(p_event)) AS states,
            ARRAY(SELECT x.figure FROM (
                SELECT f.figure FROM unnest(s.figures) AS f(figure)
                -- Not the mark of a month, that of the year known already, a year written with a date, or what the event's
                -- name holds.
                WHERE f.figure !~ '^~\d+-0(?:-0)?~$'
                    AND substring(f.figure FROM '^~\d+-0-(\d{4})~$') IS DISTINCT FROM coalesce(s.event_year, e.edition)
                    AND f.figure IS DISTINCT FROM s.event_year AND f.figure IS DISTINCT FROM s.named_year
                    AND f.figure IS DISTINCT FROM s.event_day
                    AND f.figure <> ALL (s.named)
                    AND NOT EXISTS (SELECT FROM unnest(s.figures) AS y(mark)
                                    WHERE y.mark ~ ('^~\d+-0-' || f.figure || '~$'))
                UNION
                SELECT p.price FROM unnest(memory.feed_prices(p_passage)) AS p(price)) AS x
                ORDER BY x.figure COLLATE "C") AS figures
        FROM said AS s
        CROSS JOIN LATERAL (
            SELECT coalesce(s.named_year, s.event_year,
                (SELECT min(substring(y.mark FROM '^~\d+-0-(\d{4})~$')) FROM unnest(s.figures) AS y(mark)),
                extract(year FROM p_read_at AT TIME ZONE 'UTC')::text) AS edition) AS e
    )
    SELECT 'card:' || encode(sha256(convert_to(jsonb_build_array(f.event, f.edition, p_event_on, p_change, f.figures, f.states,
            btrim(regexp_replace(memory.feed_plain(p_passage) COLLATE "C", '[[:punct:]\s]+', ' ', 'g')))::text, 'UTF8')),
        'hex'), f.event, f.edition, f.figures, f.states, memory.feed_plain(p_passage)
    FROM facts AS f;
$$;

-- Provisional, and the only place it is set: a report of the same facts in other words, such as a minor edit of a page,
-- gives its card the text of the latest read. False keeps the text of the first.
CREATE FUNCTION memory.feed_minor_edit_in_place() RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
    RETURN true;

ALTER TABLE memory.feed_contributions
    ADD COLUMN card text,
    ADD COLUMN card_event text,
    ADD COLUMN card_edition text,
    ADD COLUMN card_figures text[],
    ADD COLUMN card_states text[],
    -- The passage as memory.feed_plain folds it, so that two reports are compared without reading their pages.
    ADD COLUMN card_words text,
    -- The addresses its page was read at, among its places. NULL until the core has parsed them.
    ADD COLUMN card_pages text[],
    -- When its agent last read the page with these words, and that read if it is not the first (memory.feed_read_again).
    ADD COLUMN card_read_at timestamptz,
    ADD COLUMN card_source bigint REFERENCES memory.sources (source_id) ON DELETE SET NULL;
CREATE INDEX feed_contributions_card_source ON memory.feed_contributions (card_source) WHERE card_source IS NOT NULL;
UPDATE memory.feed_contributions AS f
SET (card, card_event, card_edition, card_figures, card_states, card_words, card_read_at) = (
    SELECT c.card, c.event, c.edition, c.figures, c.states, c.words, f.read_at
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL memory.feed_card_facts(f.event, f.change, f.event_on,
        substr(s.body, p.start_char + 1, p.end_char - p.start_char), f.read_at) AS c
    WHERE p.span_id = f.span_id);
ALTER TABLE memory.feed_contributions
    ALTER COLUMN card SET NOT NULL,
    ALTER COLUMN card_event SET NOT NULL,
    ALTER COLUMN card_edition SET NOT NULL,
    ALTER COLUMN card_figures SET NOT NULL,
    ALTER COLUMN card_states SET NOT NULL,
    ALTER COLUMN card_words SET NOT NULL,
    ALTER COLUMN card_read_at SET NOT NULL;

-- A trigger, so that no way of adding a contribution can leave the card out.
CREATE FUNCTION memory.set_feed_card() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    SELECT c.card, c.event, c.edition, c.figures, c.states, c.words
    INTO NEW.card, NEW.card_event, NEW.card_edition, NEW.card_figures, NEW.card_states, NEW.card_words
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL memory.feed_card_facts(NEW.event, NEW.change, NEW.event_on,
        substr(s.body, p.start_char + 1, p.end_char - p.start_char), NEW.read_at) AS c
    WHERE p.span_id = NEW.span_id;
    NEW.card_read_at := NEW.read_at;
    RETURN NEW;
END $$;
CREATE TRIGGER feed_contributions_card BEFORE INSERT ON memory.feed_contributions
    FOR EACH ROW EXECUTE FUNCTION memory.set_feed_card();

-- Forgetting a later read leaves no trace of when it was.
CREATE FUNCTION memory.forget_card_read() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.card_read_at := NEW.read_at;
    RETURN NEW;
END $$;
CREATE TRIGGER feed_contributions_forget_read BEFORE UPDATE OF card_source ON memory.feed_contributions
    FOR EACH ROW WHEN (NEW.card_source IS NULL) EXECUTE FUNCTION memory.forget_card_read();

-- The places of a report are the addresses of its page, then its links (core/src/memory/feed.rs). A link says nothing about
-- where the page is. An entry of a feed is one page wherever on its site the feed is read, and no other entry is.
CREATE FUNCTION memory.set_feed_card_pages() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    SELECT NEW.places[:1 + count(r.landed)
        + (SELECT count(d.final_url) FROM memory.source_reads AS d WHERE d.source_id = NEW.source_id)] INTO NEW.card_pages
    FROM memory.sources AS s CROSS JOIN LATERAL talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r
    WHERE s.source_id = NEW.source_id;
    IF NEW.entry IS NOT NULL THEN
        SELECT array_agg(DISTINCT substring(p.place FROM '^//[^/?#]+') || ' ' || e.entry_key) INTO NEW.card_pages
        FROM unnest(NEW.card_pages) AS p(place)
        JOIN memory.source_entries AS e ON e.source_id = NEW.source_id AND e.n = NEW.entry;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER feed_contributions_pages BEFORE INSERT OR UPDATE OF places ON memory.feed_contributions
    FOR EACH ROW EXECUTE FUNCTION memory.set_feed_card_pages();
UPDATE memory.feed_contributions SET places = places WHERE places IS NOT NULL;

-- What an item is about and who publishes it, in the words of its agent, as memory.feed_excluded compares names. Only
-- memory.feed_label writes it.
CREATE TABLE memory.feed_item_labels (
    contribution_id bigint PRIMARY KEY REFERENCES memory.feed_contributions (contribution_id) ON DELETE CASCADE,
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    topics text[] NOT NULL CHECK (cardinality(topics) <= 50 AND array_position(topics, NULL) IS NULL),
    -- NULL: the agent named none.
    publisher text CHECK (publisher <> '')
);
SELECT public.lina_apply_agent_rls('memory.feed_item_labels');
SELECT public.lina_apply_holder_rls('memory.feed_item_labels'::regclass);

-- Append-only. A join puts the card *other* into *card*: *parts* are the keys of both as the person saw them. A split
-- takes *contributions* out of *card* into the new card *other*; *parts* are the keys that stayed. An undo is a later row
-- that names the row it undoes.
CREATE TABLE memory.feed_card_corrections (
    correction_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    holder text NOT NULL REFERENCES memory.feed_settings (holder),
    kind text NOT NULL CHECK (kind IN ('join', 'split', 'undo')),
    card text NOT NULL,
    other text NOT NULL,
    parts text[] NOT NULL DEFAULT '{}',
    contributions bigint[] NOT NULL DEFAULT '{}',
    undoes bigint UNIQUE REFERENCES memory.feed_card_corrections (correction_id),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (card <> other),
    CHECK ((kind = 'undo') = (undoes IS NOT NULL)),
    CHECK ((kind = 'split') = (cardinality(contributions) > 0))
);
CREATE INDEX feed_card_corrections_holder ON memory.feed_card_corrections (holder);
SELECT public.lina_apply_holder_rls('memory.feed_card_corrections'::regclass);

-- The keys a signal on a card covers: those the card had, and later ones that joined a card it covers whole. So it still
-- counts when a report is taken back, or when a report that conflicts takes the card apart.
CREATE TABLE memory.feed_signal_parts (
    feedback_id bigint NOT NULL REFERENCES memory.feed_feedback (feedback_id),
    part text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    PRIMARY KEY (feedback_id, part)
);
CREATE INDEX feed_signal_parts_part ON memory.feed_signal_parts (holder, part);
SELECT public.lina_apply_holder_rls('memory.feed_signal_parts'::regclass);
INSERT INTO memory.feed_signal_parts (feedback_id, part, holder)
SELECT f.feedback_id, f.target_key, f.holder
FROM memory.feed_feedback AS f WHERE f.target_kind = 'item' AND f.signal <> 'undo';

REVOKE ALL ON memory.feed_item_labels, memory.feed_card_corrections, memory.feed_signal_parts FROM PUBLIC, lina_app;
REVOKE ALL ON SEQUENCE memory.feed_card_corrections_correction_id_seq FROM PUBLIC, lina_app;

-- Keeps what the calling agent said its own contribution is about. The first answer stays, as the contribution does.
CREATE FUNCTION memory.feed_label(p_contribution bigint, p_topics text[], p_publisher text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO memory.feed_item_labels (contribution_id, agent_id, holder, topics, publisher)
    SELECT f.contribution_id, f.agent_id, f.holder,
        ARRAY(SELECT DISTINCT memory.feed_key('topic', t) FROM unnest(p_topics) AS t), memory.feed_key('source', p_publisher)
    FROM memory.feed_contributions AS f
    WHERE f.contribution_id = p_contribution AND f.agent_id = public.lina_current_agent()
        AND f.holder = public.lina_current_person()
    ON CONFLICT (contribution_id) DO NOTHING;
$$;

-- The current person's corrections that nothing undid.
CREATE FUNCTION memory.feed_corrections() RETURNS SETOF memory.feed_card_corrections
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT c.* FROM memory.feed_card_corrections AS c
    WHERE c.holder = public.lina_current_person() AND c.kind <> 'undo'
        AND NOT EXISTS (SELECT FROM memory.feed_card_corrections AS u WHERE u.undoes = c.correction_id);
$$;

-- Whether one of two reports of an event, its day and its change only says less: its further figures are among the other's.
-- They must hold a time or a day, for two events may share a price. The fuller one may add no day, and no time to a time:
-- an extra show is news. Provisional, with memory.feed_same_report: how far reports may differ and still share a card.
CREATE FUNCTION memory.feed_fewer_figures(p_one text[], p_two text[]) RETURNS boolean
    LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    a_time constant text := '^\d+:\d\d$';
    -- Or a date's own year.
    a_day constant text := '^~\d+-\d+(?:-\d+)?~$';
    v_less text[] := CASE WHEN cardinality(p_one) <= cardinality(p_two) THEN p_one ELSE p_two END;
    v_more text[] := CASE WHEN cardinality(p_one) <= cardinality(p_two) THEN p_two ELSE p_one END;
    v_timed boolean;
BEGIN
    IF NOT v_less <@ v_more THEN
        RETURN false;
    END IF;
    v_timed := EXISTS (SELECT FROM unnest(v_less) AS f(figure) WHERE f.figure ~ a_time);
    RETURN (v_timed OR EXISTS (SELECT FROM unnest(v_less) AS f(figure) WHERE f.figure ~ a_day))
        AND NOT EXISTS (SELECT FROM unnest(v_more) AS f(figure)
                        WHERE f.figure <> ALL (v_less) AND (f.figure ~ a_day OR (v_timed AND f.figure ~ a_time)));
END $$;

-- The passage of a report and the page it stands on. For an entry of a feed that is the entry's title and words
-- (0404): what another entry says, or the reader wrote around it, proves nothing.
CREATE FUNCTION memory.feed_quote(p_report memory.feed_contributions) RETURNS TABLE (words text, page text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT substr(s.body, p.start_char + 1, p.end_char - p.start_char),
        CASE WHEN p_report.entry IS NULL THEN s.body ELSE (
            SELECT split_part(b.body, E'\n', 1) || E'\n' || CASE WHEN strpos(b.body, E'\n> ') > 0
                THEN split_part(substr(b.body, strpos(b.body, E'\n> ') + 3), E'\n', 1) ELSE '' END
            FROM memory.source_entries AS e
            CROSS JOIN LATERAL (SELECT substr(s.body, e.start_char + 1, e.end_char - e.start_char) AS body) AS b
            WHERE e.source_id = p_report.source_id AND e.n = p_report.entry) END
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id) WHERE p.span_id = p_report.span_id;
$$;

-- The times and numbers of each page a report rests on, so that a page is read once and not again for each two reports.
-- A number has its Korean unit beside it too, and no currency: the page may write that another way. The 19 of 19:00 or the
-- 7 of 7 pm is no number of its own: a hall 19 is news on such a page.
CREATE TABLE memory.feed_page_figures (
    source_id bigint NOT NULL REFERENCES memory.sources (source_id) ON DELETE CASCADE,
    -- The entry of a feed. -1: a page.
    entry integer NOT NULL,
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    figures text[] NOT NULL,
    PRIMARY KEY (source_id, entry)
);
SELECT public.lina_apply_agent_rls('memory.feed_page_figures');
SELECT public.lina_apply_holder_rls('memory.feed_page_figures'::regclass);
REVOKE ALL ON memory.feed_page_figures FROM PUBLIC, lina_app;

-- Only what surrounds a time is read as memory.feed_figures reads it, for that is too slow for a page.
CREATE FUNCTION memory.feed_figures_of_page(p_page text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    WITH page AS MATERIALIZED (
        SELECT regexp_replace(lower(normalize(p_page, NFKC)), '(\d),(?=\d{3}(?:\D|$))', '\1', 'g') AS body
    )
    SELECT ARRAY(
        SELECT u.figure
        FROM page AS g
        CROSS JOIN LATERAL regexp_matches(g.body,
            '(?<![\d.]|\d:|시\s{0,2})0*(\d+(?:\.\d+)?)(?!\d|\.\d|:\d|\s*(?:[ap]\.?m\M|시(?!간)))(?:\s*(백만|천만|[천만억]))?', 'g') AS n(m)
        CROSS JOIN LATERAL (VALUES (n.m[1]), (n.m[1] || n.m[2])) AS u(figure)
        WHERE u.figure IS NOT NULL
        UNION
        SELECT f.figure
        FROM page AS g
        CROSS JOIN LATERAL unnest(memory.feed_figures((
            SELECT string_agg(w.m[1], E'\n')
            FROM regexp_matches(g.body, '((?:\S+\s+){0,3}\S*(?:\d:\d|\d\s*(?:[ap]\.?m|시)|\mnoon\M|\mmidnight\M|정오|자정)\S*(?:\s+\S+){0,2})',
                'g') AS w(m)))) AS f(figure)
        WHERE f.figure ~ ':');
$$;

CREATE FUNCTION memory.keep_page_figures() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM memory.feed_page_figures AS k
                   WHERE k.source_id = NEW.source_id AND k.entry = coalesce(NEW.entry, -1)) THEN
        INSERT INTO memory.feed_page_figures (source_id, entry, agent_id, holder, figures)
        SELECT s.source_id, coalesce(NEW.entry, -1), s.agent_id, s.holder, memory.feed_figures_of_page(q.page)
        FROM memory.sources AS s CROSS JOIN LATERAL memory.feed_quote(NEW) AS q
        WHERE s.source_id = NEW.source_id
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER feed_contributions_figures AFTER INSERT ON memory.feed_contributions
    FOR EACH ROW EXECUTE FUNCTION memory.keep_page_figures();
INSERT INTO memory.feed_page_figures (source_id, entry, agent_id, holder, figures)
SELECT DISTINCT ON (s.source_id, f.entry) s.source_id, coalesce(f.entry, -1), s.agent_id, s.holder,
    memory.feed_figures_of_page(q.page)
FROM memory.feed_contributions AS f JOIN memory.sources AS s USING (source_id)
CROSS JOIN LATERAL memory.feed_quote(f) AS q;

-- Whether each of *p_figures*, as memory.feed_card_facts gives them, stands on the page of *p_report*. None is a day: a
-- report that adds one never gets here.
CREATE FUNCTION memory.feed_on_page(p_figures text[], p_report memory.feed_contributions) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((
        SELECT ARRAY(SELECT regexp_replace(f.figure, ' [a-z]+$', '') FROM unnest(p_figures) AS f(figure)) <@ k.figures
        FROM memory.feed_page_figures AS k
        WHERE k.source_id = p_report.source_id AND k.entry = coalesce(p_report.entry, -1)), false);
$$;

-- Whether one of two reports only quotes more of the same words. The longer quote must stand on the page of the shorter:
-- what a page added or changed since is news.
CREATE FUNCTION memory.feed_same_quote(p_one memory.feed_contributions, p_two memory.feed_contributions) RETURNS boolean
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_one record;
    v_two record;
BEGIN
    -- Most pairs end here, without their pages.
    IF strpos(p_one.card_words, p_two.card_words) = 0 AND strpos(p_two.card_words, p_one.card_words) = 0 THEN
        RETURN false;
    END IF;
    SELECT * INTO v_one FROM memory.feed_quote(p_one);
    SELECT * INTO v_two FROM memory.feed_quote(p_two);
    RETURN coalesce((strpos(p_two.card_words, p_one.card_words) > 0 AND strpos(v_one.page, v_two.words) > 0)
                 OR (strpos(p_one.card_words, p_two.card_words) > 0 AND strpos(v_two.page, v_one.words) > 0), false);
END $$;

-- Whether two reports of one event name, edition, day and change belong on one card. Provisional. Beside the same quote,
-- equal or fewer figures do, unless
--   the change is "changed", for two changes of one event may name the same time,
--   one states another condition of the event, or free entry where the other has a price, or
--   both read one address and a figure of only one is not on the other's page: that page changed.
CREATE FUNCTION memory.feed_same_report(p_one memory.feed_contributions, p_two memory.feed_contributions) RETURNS boolean
    LANGUAGE plpgsql STABLE SECURITY DEFINER COST 10000 SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    a_price constant text := ' (?:won|dollars|euros|pounds|yen)$';
    v_more memory.feed_contributions := p_one;
    v_less memory.feed_contributions := p_two;
BEGIN
    IF cardinality(p_one.card_figures) < cardinality(p_two.card_figures) THEN
        v_more := p_two;
        v_less := p_one;
    END IF;
    IF p_one.change <> 'changed'
       AND array_remove(p_one.card_states, 'free') = array_remove(p_two.card_states, 'free')
       AND NOT (('free' = ANY (p_one.card_states)) <> ('free' = ANY (p_two.card_states))
                AND EXISTS (SELECT FROM unnest(CASE WHEN 'free' = ANY (p_one.card_states) THEN p_two.card_figures
                                                    ELSE p_one.card_figures END) AS f(figure) WHERE f.figure ~ a_price))
       AND ((p_one.card_figures = p_two.card_figures AND cardinality(p_one.card_figures) > 0
             AND (p_one.event_on IS NOT NULL
                  OR EXISTS (SELECT FROM unnest(p_one.card_figures) AS f(figure) WHERE f.figure ~ '^~\d+-\d+~$')))
            OR (p_one.event_on IS NOT NULL AND memory.feed_fewer_figures(p_one.card_figures, p_two.card_figures)
                AND ((p_one.card_pages && p_two.card_pages) IS NOT TRUE
                     OR memory.feed_on_page(ARRAY(SELECT unnest(v_more.card_figures) EXCEPT SELECT unnest(v_less.card_figures)),
                                            v_less)))) THEN
        RETURN true;
    END IF;
    RETURN memory.feed_same_quote(p_one, p_two);
END $$;

-- Every contribution the current person may read, with its card. *part* is its own key, or the card a split gave it.
-- *grp* puts together the parts of which each fits every other. A part that fits two which do not fit each other is
-- uncertain and stays alone. Reports that name no day are put together by themselves first, and join the one group whose
-- words they quote. *joins* are the person's joins behind the card, whose id is that of the latest one, else that of its
-- group: the same for the same reports in any order. With p_event only the reports of that event, and then only *part* and
-- *grp* are complete.
-- A later report of split-out words follows them, and one from their page does not go back to what stayed.
-- With p_excluding, what an excluded source brought is left out, by address or by the publisher's name, and an excluded
-- topic takes every card of an event, whichever agent named the topic for any report of it: also when an event has that
-- name. It answers for the person and is no function of the app's: feed_cards refuses an agent.
CREATE FUNCTION memory.feed_card_items(p_event text, p_excluding boolean)
    RETURNS TABLE (contribution_id bigint, part text, grp text, card text, joins bigint[], event_name text, change text,
                   event_on date, read_at timestamptz)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE excluded AS MATERIALIZED (
        SELECT f.target_kind AS kind, f.target_key AS key, memory.feed_plain(f.target_key) AS plain
        FROM memory.feed_standing(public.lina_current_person()) AS f
        WHERE p_excluding AND f.signal = 'exclude'
    ), corrections AS MATERIALIZED (
        SELECT * FROM memory.feed_corrections()
    ), readable AS MATERIALIZED (
        SELECT f.contribution_id, f.card, f.card_event, f.card_edition, f.card_pages, f.change, f.event_on,
            f.card_read_at AS read_at, f AS report, l.publisher,
            EXISTS (SELECT FROM excluded AS x
                    WHERE x.kind = 'topic' AND (x.key = ANY (l.topics)
                        OR x.plain IN (memory.feed_plain(f.event), f.card_event))) AS off_topic
        FROM memory.feed_contributions AS f
        LEFT JOIN memory.feed_item_labels AS l USING (contribution_id)
        WHERE f.holder = ANY ((SELECT public.lina_current_holders())::text[]) AND f.withdrawn_at IS NULL
            AND (p_event IS NULL OR f.card_event = p_event)
    ), apart AS MATERIALIZED (
        SELECT DISTINCT ON (m.id) m.id, c.other AS card
        FROM corrections AS c CROSS JOIN LATERAL unnest(c.contributions) AS m(id)
        ORDER BY m.id, c.correction_id DESC
    ), moved AS MATERIALIZED (
        SELECT c.correction_id, c.other, c.parts, f.card, f.card_event, f.card_edition, f.card_pages, f.change, f.event_on,
            f AS report
        FROM corrections AS c JOIN memory.feed_contributions AS f ON f.contribution_id = ANY (c.contributions)
        WHERE f.holder = ANY ((SELECT public.lina_current_holders())::text[])
    ), followed AS MATERIALIZED (
        SELECT DISTINCT ON (r.contribution_id) r.contribution_id AS id, m.other AS card
        FROM readable AS r
        JOIN moved AS m ON m.card_event = r.card_event AND m.card_edition = r.card_edition AND m.change = r.change
            AND m.event_on IS NOT DISTINCT FROM r.event_on AND r.card <> ALL (m.parts)
        WHERE r.contribution_id NOT IN (SELECT a.id FROM apart AS a)
            AND (m.card = r.card OR memory.feed_same_quote(m.report, r.report))
            AND NOT EXISTS (SELECT FROM readable AS s WHERE s.card = ANY (m.parts) AND memory.feed_same_quote(s.report, r.report))
        ORDER BY r.contribution_id, m.correction_id DESC
    ), items AS MATERIALIZED (
        SELECT r.*, coalesce(a.card, w.card, r.card) AS part, coalesce(a.card, w.card) IS NOT NULL AS split
        FROM readable AS r
        LEFT JOIN apart AS a ON a.id = r.contribution_id
        LEFT JOIN followed AS w ON w.id = r.contribution_id
        WHERE NOT EXISTS (SELECT FROM excluded AS x
                          CROSS JOIN LATERAL unnest((r.report).places || r.publisher) AS p(key)
                          WHERE x.kind = 'source' AND memory.feed_covers('source', x.key, p.key))
    ), compared AS MATERIALIZED (
        SELECT a.part AS one, b.part AS two, memory.feed_same_report(a.report, b.report) AS fit,
            coalesce(a.card_pages && b.card_pages, false) AS one_page,
            EXISTS (SELECT FROM moved AS m
                    WHERE (a.card_pages && b.card_pages) IS NOT TRUE
                        AND ((m.card_pages && a.card_pages AND b.part = ANY (m.parts))
                             OR (m.card_pages && b.card_pages AND a.part = ANY (m.parts)))) AS parted
        FROM items AS a
        JOIN items AS b ON b.card_event = a.card_event AND b.card_edition = a.card_edition AND b.change = a.change
            AND b.part > a.part AND b.event_on IS NOT DISTINCT FROM a.event_on
        WHERE NOT a.split AND NOT b.split
    ), fits AS MATERIALIZED (
        -- Two reads of one address that do not fit keep their parts apart, whatever a third site says.
        SELECT c.one, c.two FROM compared AS c
        GROUP BY c.one, c.two
        HAVING bool_or(c.fit) AND NOT bool_or(c.parted OR (c.one_page AND NOT c.fit))
    ), pairs AS MATERIALIZED (
        SELECT f.one, f.two FROM fits AS f UNION ALL SELECT f.two, f.one FROM fits AS f
    ), near AS MATERIALIZED (
        SELECT n.one, array_agg(n.two ORDER BY n.two) AS parts
        FROM (SELECT p.one, p.two FROM pairs AS p UNION SELECT p.one, p.one FROM pairs AS p) AS n
        GROUP BY n.one
    ), unsure AS MATERIALIZED (
        -- One of the parts it fits does not fit another of them. Whole sets: to look at each three parts takes seconds
        -- where a page was read sixty times.
        SELECT DISTINCT p.one AS part
        FROM pairs AS p JOIN near AS a ON a.one = p.one JOIN near AS b ON b.one = p.two
        WHERE a.parts <> b.parts AND NOT a.parts <@ b.parts
    ), sure AS MATERIALIZED (
        SELECT p.one, min(p.two) AS two FROM pairs AS p
        WHERE p.one NOT IN (SELECT u.part FROM unsure AS u) AND p.two NOT IN (SELECT u.part FROM unsure AS u)
        GROUP BY p.one
    ), alike AS MATERIALIZED (
        SELECT i.part, least(i.part, s.two) AS grp
        FROM (SELECT DISTINCT n.part FROM items AS n) AS i LEFT JOIN sure AS s ON s.one = i.part
    ), dayless AS MATERIALIZED (
        SELECT g.grp, min(h.grp) AS dated
        FROM items AS n
        JOIN items AS d ON d.card_event = n.card_event AND d.change = n.change AND d.event_on IS NOT NULL
        JOIN alike AS g ON g.part = n.part
        JOIN alike AS h ON h.part = d.part
        WHERE n.event_on IS NULL AND NOT n.split AND NOT d.split
            -- Without a year in either passage the page may be about the next edition by now.
            AND (d.card_edition = n.card_edition
                 OR (n.report).card_words || ' ' || (d.report).card_words ~ ('(?<!\d)' || d.card_edition || '(?!\d)'))
            AND memory.feed_same_quote(n.report, d.report)
        GROUP BY g.grp
        HAVING count(DISTINCT h.grp) = 1
    ), grouped AS MATERIALIZED (
        SELECT g.part, coalesce(d.dated, g.grp) AS grp FROM alike AS g LEFT JOIN dayless AS d USING (grp)
    ), touched AS MATERIALIZED (
        SELECT DISTINCT g.grp, c.correction_id AS id
        FROM corrections AS c JOIN grouped AS g ON g.part = ANY (c.parts)
        WHERE c.kind = 'join'
    ), chained AS MATERIALIZED (
        SELECT a.id AS one, b.id AS two FROM touched AS a JOIN touched AS b ON b.grp = a.grp
        UNION
        -- Also through a part of which no report is left.
        SELECT a.correction_id, b.correction_id FROM corrections AS a JOIN corrections AS b ON b.parts && a.parts
        WHERE a.kind = 'join' AND b.kind = 'join'
    ), walk AS (
        SELECT t.grp, t.id FROM touched AS t
        UNION
        SELECT w.grp, c.two FROM walk AS w JOIN chained AS c ON c.one = w.id
    ), rooted AS MATERIALIZED (
        SELECT w.grp, array_agg(w.id ORDER BY w.id) AS joins,
            (SELECT c.card FROM corrections AS c WHERE c.correction_id = max(w.id)) AS card
        FROM walk AS w GROUP BY w.grp
    )
    SELECT i.contribution_id, i.part, i.grp, i.card, i.joins, i.card_event, i.change, i.event_on, i.read_at
    FROM (SELECT n.contribution_id, n.part, n.card_event, n.change, n.event_on, n.read_at, g.grp,
              coalesce(r.card, g.grp) AS card, coalesce(r.joins, '{}') AS joins,
              bool_or(EXISTS (SELECT FROM readable AS o WHERE o.off_topic AND o.card_event = n.card_event
                                  AND o.card_edition = n.card_edition)) OVER (PARTITION BY coalesce(r.card, g.grp)) AS card_off
          FROM items AS n JOIN grouped AS g USING (part) LEFT JOIN rooted AS r USING (grp)) AS i
    WHERE NOT i.card_off;
$$;

-- The card an id opens now. Every key of a card opens it, so an id the person saw stays good when the card gets another
-- one. So does the key of a joined part, that of a report since split out, which opens what stayed, and that of a report
-- since taken back if one card still fits it. NULL: none.
CREATE FUNCTION memory.feed_card_of(p_id text) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH items AS MATERIALIZED (
        SELECT * FROM memory.feed_card_items(NULL, true)
    )
    SELECT coalesce(
        (SELECT i.card FROM items AS i WHERE i.part = p_id LIMIT 1),
        (SELECT i.card FROM items AS i JOIN memory.feed_corrections() AS c ON c.correction_id = ANY (i.joins)
         WHERE p_id = c.card OR p_id = ANY (c.parts) LIMIT 1),
        (SELECT i.card FROM memory.feed_corrections() AS c JOIN items AS i ON i.part = ANY (c.parts)
         WHERE c.kind = 'split'
             AND (p_id = c.card OR p_id IN (SELECT f.card FROM memory.feed_contributions AS f
                                            WHERE f.contribution_id = ANY (c.contributions)))
         ORDER BY c.correction_id DESC, i.part LIMIT 1),
        (SELECT min(i.card) FROM memory.feed_contributions AS gone
         JOIN items AS i ON i.event_name = gone.card_event AND i.change = gone.change
             AND i.event_on IS NOT DISTINCT FROM gone.event_on
         JOIN memory.feed_contributions AS f ON f.contribution_id = i.contribution_id
             AND f.card_edition = gone.card_edition AND f.card = i.part
         WHERE gone.card = p_id AND gone.withdrawn_at IS NOT NULL
             AND gone.holder = ANY ((SELECT public.lina_current_holders())::text[])
             AND memory.feed_same_report(gone, f)
         HAVING count(DISTINCT i.card) = 1));
$$;

-- The current person's cards with the contributions each rests on: one row for each, and first the one whose words the
-- card shows. *place* orders the cards, the latest contribution first, and is the p_before of the next page. With p_card
-- the card that id opens, hidden or not. Otherwise the hidden cards or the others. A signal counts for a card when it
-- covers one of its parts, but a card is read only when every part is. Hiding must cover every part of a group, so that no
-- news is hidden with an old report; in a joined card one hidden group is enough. *linked* names the person's other cards
-- on an event of the same name; *unsure* marks one of the same change and day, or without a day, which may be the same.
-- *passage* is NULL where it no longer matches its digest: the core leaves that contribution out and still turns the page.
CREATE FUNCTION memory.feed_cards(p_card text, p_before bigint, p_limit integer, p_hidden boolean)
    RETURNS TABLE (card text, place bigint, state jsonb, feedback jsonb, corrections jsonb, linked jsonb,
                   contribution_id bigint, agent_id text, holder text, turn_id uuid, source_id bigint, span_id bigint,
                   passage text, link text, title text, event text, change text, summary text, reason text,
                   event_on date, published_on date, read_at timestamptz, created_at timestamptz)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_card text := CASE WHEN p_card IS NOT NULL THEN memory.feed_card_of(p_card) END;
BEGIN
    IF public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'an agent may not read the person''s cards' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN QUERY
    WITH said AS MATERIALIZED (
        SELECT f.feedback_id, f.signal, p.part
        FROM memory.feed_standing(public.lina_current_person()) AS f JOIN memory.feed_signal_parts AS p USING (feedback_id)
        WHERE f.target_kind = 'item'
    ), items AS MATERIALIZED (
        SELECT i.*, row_number() OVER (
            PARTITION BY i.card
            ORDER BY CASE WHEN memory.feed_minor_edit_in_place() THEN i.read_at END DESC,
                CASE WHEN memory.feed_minor_edit_in_place() THEN i.contribution_id END DESC, i.read_at, i.contribution_id
        ) AS nth, max(i.contribution_id) OVER (PARTITION BY i.card) AS place
        FROM memory.feed_card_items(NULL, true) AS i
    ), hidden AS MATERIALIZED (
        SELECT DISTINCT g.card
        FROM (SELECT i.card, bool_and(i.part IN (SELECT s.part FROM said AS s WHERE s.signal = 'hide')) AS whole
              FROM items AS i GROUP BY i.card, i.grp) AS g
        WHERE g.whole
    ), seen AS MATERIALIZED (
        SELECT i.card FROM items AS i GROUP BY i.card
        HAVING bool_and(i.part IN (SELECT s.part FROM said AS s WHERE s.signal = 'read'))
    ), given AS MATERIALIZED (
        SELECT DISTINCT i.card, s.feedback_id, s.signal
        FROM items AS i JOIN said AS s USING (part)
        WHERE CASE s.signal WHEN 'hide' THEN i.card IN (SELECT h.card FROM hidden AS h)
                            WHEN 'read' THEN i.card IN (SELECT r.card FROM seen AS r) ELSE true END
    ), heads AS MATERIALIZED (
        SELECT i.card, i.change, i.place, i.joins, i.card IN (SELECT h.card FROM hidden AS h) AS hidden,
            (SELECT d.event_on FROM items AS d WHERE d.card = i.card AND d.event_on IS NOT NULL ORDER BY d.nth LIMIT 1)
                AS event_on
        FROM items AS i WHERE i.nth = 1
    ), page AS MATERIALIZED (
        SELECT h.* FROM heads AS h
        WHERE CASE WHEN p_card IS NULL THEN h.hidden = p_hidden AND (p_before IS NULL OR h.place < p_before)
                   ELSE h.card = v_card END
        ORDER BY h.place DESC
        LIMIT p_limit
    ), described AS MATERIALIZED (
        SELECT p.card, p.place, g.state || jsonb_build_object('hidden', p.hidden, 'excluded', false, 'followed', false) AS state,
            g.feedback,
            (SELECT coalesce(jsonb_agg(jsonb_build_object('id', c.correction_id, 'kind', c.kind) ORDER BY c.correction_id),
                             '[]')
             FROM memory.feed_corrections() AS c
             WHERE c.correction_id = ANY (p.joins)
                 OR (c.kind = 'split'
                     AND EXISTS (SELECT FROM items AS i WHERE i.card = p.card AND i.part = ANY (c.parts || c.other))))
                AS corrections,
            (SELECT coalesce(jsonb_agg(jsonb_build_object(
                        'card', h.card, 'change', h.change, 'event_on', h.event_on, 'hidden', h.hidden,
                        'unsure', h.change = p.change AND coalesce(h.event_on = p.event_on, true)) ORDER BY h.place),
                             '[]')
             FROM heads AS h
             WHERE h.card <> p.card
                 AND h.card IN (SELECT o.card FROM items AS o
                                WHERE o.event_name IN (SELECT m.event_name FROM items AS m WHERE m.card = p.card))) AS linked
        FROM page AS p
        CROSS JOIN LATERAL (
            SELECT jsonb_build_object('read', coalesce(bool_or(s.signal = 'read'), false),
                    'saved', coalesce(bool_or(s.signal = 'save'), false),
                    'fewer', coalesce(bool_or(s.signal = 'fewer'), false)) AS state,
                coalesce(jsonb_agg(jsonb_build_object('id', s.feedback_id, 'signal', s.signal) ORDER BY s.feedback_id)
                         FILTER (WHERE s.feedback_id IS NOT NULL), '[]') AS feedback
            FROM given AS s WHERE s.card = p.card) AS g
    )
    SELECT d.card, d.place, d.state, d.feedback, d.corrections, d.linked,
        f.contribution_id, f.agent_id, f.holder, f.turn_id, f.source_id, f.span_id, checked.text, f.link, f.title,
        f.event, f.change, f.summary, f.reason, f.event_on, f.published_on, f.read_at, f.created_at
    FROM described AS d
    JOIN items AS i ON i.card = d.card
    JOIN memory.feed_contributions AS f ON f.contribution_id = i.contribution_id
    CROSS JOIN LATERAL memory.read_span(f.span_id) AS checked
    ORDER BY d.place DESC, i.nth;
END $$;

-- What holds for an item is what holds for its card. An id that opens none has only the signals given on it.
CREATE OR REPLACE FUNCTION memory.feed_target_state(p_kind text, p_key text) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(
        CASE WHEN p_kind = 'item' THEN (SELECT c.state FROM memory.feed_cards(p_key, NULL, 1, NULL) AS c LIMIT 1) END,
        (SELECT jsonb_build_object(
            'read', coalesce(bool_or(f.signal = 'read'), false),
            'saved', coalesce(bool_or(f.signal = 'save'), false),
            'hidden', coalesce(bool_or(f.signal = 'hide'), false),
            'fewer', coalesce(bool_or(f.signal = 'fewer'), false),
            'excluded', memory.feed_excluded(CASE WHEN p_kind = 'topic' THEN ARRAY[p_key] END,
                                             CASE WHEN p_kind = 'source' THEN ARRAY[p_key] END),
            'followed', EXISTS (SELECT 1 FROM memory.feed_follows AS w
                                WHERE w.holder = public.lina_current_person() AND w.removed_at IS NULL
                                    AND w.kind = p_kind AND w.subject_key = p_key))
         FROM memory.feed_standing(public.lina_current_person()) AS f
         WHERE f.target_kind = p_kind AND f.target_key = p_key));
$$;

-- Makes the signal p_feedback on p_key cover every part its card has now. For a card a split gave, also the keys its reports
-- have without the split, so that the signal outlasts an undo, but not one that a report which stayed has too. A report that is being added holds the lock
-- shared until it is there, so none of the card is missed.
CREATE FUNCTION memory.feed_cover_card(p_feedback bigint, p_holder text, p_key text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_card text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.feed_signal_parts ' || p_holder, 0));
    v_card := memory.feed_card_of(p_key);
    WITH items AS MATERIALIZED (
        SELECT i.contribution_id, i.part, i.card FROM memory.feed_card_items(NULL, true) AS i
    )
    INSERT INTO memory.feed_signal_parts (feedback_id, part, holder)
    SELECT p_feedback, p_key, p_holder
    UNION
    SELECT p_feedback, i.part, p_holder FROM items AS i WHERE i.card = v_card
    UNION
    SELECT p_feedback, f.card, p_holder
    FROM items AS i JOIN memory.feed_contributions AS f USING (contribution_id)
    WHERE i.card = v_card AND f.card NOT IN (SELECT o.part FROM items AS o)
    ON CONFLICT DO NOTHING;
END $$;

CREATE FUNCTION memory.keep_signal_parts() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.feed_cover_card(NEW.feedback_id, NEW.holder, NEW.target_key);
    RETURN NULL;
END $$;
CREATE TRIGGER feed_feedback_parts AFTER INSERT ON memory.feed_feedback
    FOR EACH ROW WHEN (NEW.target_kind = 'item' AND NEW.signal <> 'undo') EXECUTE FUNCTION memory.keep_signal_parts();

-- As in 0402, except that a signal which already stands on an item covers what its card has got since.
CREATE OR REPLACE FUNCTION memory.feed_feedback_add(p_request uuid, p_signal text, p_target_kind text, p_target text,
                                                    p_compared text) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_input jsonb := jsonb_build_object('do', p_signal, 'kind', p_target_kind, 'target', p_target);
    v_key text := memory.feed_key(p_target_kind, p_compared);
    v_row memory.feed_feedback%ROWTYPE;
    v_repeated boolean;
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    SELECT * INTO v_row FROM memory.feed_standing(v_person) AS f
    WHERE f.signal = p_signal AND f.target_kind = p_target_kind
        AND f.target_key = v_key;
    v_repeated := FOUND;
    IF NOT v_repeated THEN
        INSERT INTO memory.feed_feedback (holder, signal, target_kind, target, target_key)
        VALUES (v_person, p_signal, p_target_kind, p_target, v_key)
        RETURNING * INTO v_row;
    ELSIF p_target_kind = 'item' THEN
        PERFORM memory.feed_cover_card(v_row.feedback_id, v_person, v_key);
    END IF;
    RETURN memory.feed_finish(v_person, p_request, v_input,
        memory.feed_feedback_json(v_row, false, v_repeated),
        p_signal = 'exclude' AND NOT v_repeated);
END $$;

-- Whether a report brings the current person news, also when they are done with its card: words that did not stand on its
-- page when an agent last read that before, whichever card the report of that read is on, or free entry that none of
-- *p_known* mentions, the other reports of its card. A read older than one already known brings news only if no known page
-- has its words. The read the report itself is from tells nothing of the page before it: what was first reported from it is
-- left out, and an earlier report that its agent repeated from it counts with its first read. Other spacing, quote marks or
-- upper and lower case are the same words. With *p_since* its own agent said the same after an earlier read, at that time,
-- and only reads since then count. Provisional. Of reports from different sites that share a card, no rule here can tell
-- that one names another hall.
CREATE FUNCTION memory.feed_news(p_report memory.feed_contributions, p_known bigint[], p_since timestamptz) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH known AS MATERIALIZED (
        SELECT f.contribution_id, CASE WHEN f.card_source = n.source_id THEN f.read_at ELSE f.card_read_at END AS card_read_at,
            f.card_states, f.card_pages && p_report.card_pages AND f.source_id <> n.source_id AS one_page,
            -- Most pages have the very words, and only the others are folded.
            coalesce(CASE WHEN strpos(g.body, m.words) > 0 THEN true
                          ELSE strpos(memory.feed_plain(g.body), p_report.card_words) > 0 END, false) AS told
        FROM memory.feed_contributions AS f
        CROSS JOIN (SELECT coalesce(p_report.card_source, p_report.source_id) AS source_id) AS n
        CROSS JOIN LATERAL memory.feed_quote(f) AS q
        CROSS JOIN memory.feed_quote(p_report) AS m
        -- A later read of an entry shows the same words, or it is another entry.
        LEFT JOIN memory.sources AS s ON s.source_id = f.card_source AND f.card_source <> n.source_id AND f.entry IS NULL
        CROSS JOIN LATERAL (SELECT coalesce(s.body, q.page) AS body) AS g
        WHERE f.holder = ANY ((SELECT public.lina_current_holders())::text[]) AND f.withdrawn_at IS NULL
            AND f.contribution_id <> p_report.contribution_id
            AND (f.contribution_id = ANY (p_known)
                 OR (f.card_event = p_report.card_event AND f.card_pages && p_report.card_pages))
    ), reads AS (
        SELECT k.* FROM known AS k WHERE k.one_page AND (p_since IS NULL OR k.card_read_at > p_since)
    )
    SELECT CASE WHEN EXISTS (SELECT FROM reads AS r WHERE r.card_read_at > p_report.card_read_at)
                THEN NOT EXISTS (SELECT FROM reads AS r WHERE r.told)
                ELSE coalesce((SELECT NOT r.told FROM reads AS r ORDER BY r.card_read_at DESC, r.contribution_id DESC LIMIT 1),
                              false) END
        OR ('free' = ANY (p_report.card_states) AND cardinality(p_known) > 0
            AND NOT EXISTS (SELECT FROM known AS k
                            WHERE k.contribution_id = ANY (p_known) AND (k.told OR 'free' = ANY (k.card_states))));
$$;

-- A new report in a group that a signal covers whole is covered too, for each person who may read it, also through a
-- group. News leaves the card unread and shows it again: also where its words, or the other half of a joined card, were
-- covered before. The writer learns nothing of it. What a person excluded does not count here, or it would decide what is
-- hidden once they undo that. It runs when the report's places are known, and when its agent reads the same words again.
-- Two locks for each person, in one order for all: the first makes a signal wait for the reports under way and them for
-- it, the second makes reports take turns: of two that conflict, only the first may join a hidden card. A person without
-- signals on cards needs no turn.
CREATE FUNCTION memory.extend_signal_parts() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_writer text := coalesce(current_setting('lina.holder', true), '');
    v_since timestamptz := CASE WHEN TG_OP = 'UPDATE' AND OLD.card_read_at <> NEW.card_read_at THEN OLD.card_read_at END;
    v_person text;
    v_part text;
    v_known bigint[];
    v_parts text[];
    v_news boolean;
BEGIN
    FOR v_person IN
        SELECT r.reader COLLATE "C" FROM (
            SELECT NEW.holder AS reader WHERE NEW.holder NOT LIKE 'group:%'
            UNION ALL
            SELECT CASE WHEN p.owner THEN 'owner' ELSE 'roster:' || p.person_id END
            FROM memory.group_members AS g JOIN memory.people AS p USING (person_id)
            WHERE 'group:' || g.group_id = NEW.holder) AS r
        ORDER BY 1
    LOOP
        PERFORM pg_advisory_xact_lock_shared(hashtextextended('memory.feed_signal_parts ' || v_person, 0));
        CONTINUE WHEN NOT EXISTS (SELECT FROM memory.feed_signal_parts AS p WHERE p.holder = v_person);
        PERFORM pg_advisory_xact_lock(hashtextextended('memory.feed_signal_turns ' || v_person, 0));
        -- The cards of that person, as they see them.
        PERFORM set_config('lina.holder', v_person, true);
        IF v_since IS NOT NULL THEN
            v_news := memory.feed_news(NEW, NULL, v_since);
        ELSE
            WITH items AS MATERIALIZED (
                SELECT i.contribution_id, i.part, i.grp FROM memory.feed_card_items(NEW.card_event, false) AS i
            )
            SELECT n.part, array_agg(i.contribution_id), array_agg(DISTINCT i.part) INTO v_part, v_known, v_parts
            FROM items AS n JOIN items AS i ON i.grp = n.grp AND i.contribution_id <> n.contribution_id
            WHERE n.contribution_id = NEW.contribution_id
            GROUP BY n.part;
            v_news := memory.feed_news(NEW, v_known, NULL);
            INSERT INTO memory.feed_signal_parts (feedback_id, part, holder)
            SELECT p.feedback_id, v_part, v_person
            FROM memory.feed_signal_parts AS p JOIN memory.feed_feedback AS f USING (feedback_id)
            WHERE p.holder = v_person AND p.part = ANY (v_parts) AND (f.signal NOT IN ('read', 'hide') OR NOT v_news)
            GROUP BY p.feedback_id
            HAVING count(*) = cardinality(v_parts)
            ON CONFLICT DO NOTHING;
        END IF;
        IF v_news THEN
            -- Joins may reach cards of other events.
            WITH items AS MATERIALIZED (
                SELECT i.contribution_id, i.part, i.grp, i.card
                FROM memory.feed_card_items(CASE WHEN NOT EXISTS (SELECT FROM memory.feed_corrections() AS c WHERE c.kind = 'join')
                                                 THEN NEW.card_event END, false) AS i
            )
            DELETE FROM memory.feed_signal_parts AS p
            USING memory.feed_feedback AS f
            WHERE f.feedback_id = p.feedback_id AND f.signal IN ('read', 'hide') AND p.holder = v_person
                AND p.part IN (SELECT NEW.card
                               UNION ALL
                               SELECT i.part FROM items AS n JOIN items AS i ON i.card = n.card
                               WHERE n.contribution_id = NEW.contribution_id AND (i.part = n.part OR i.grp <> n.grp));
        END IF;
    END LOOP;
    PERFORM set_config('lina.holder', v_writer, true);
    RETURN NULL;
END $$;
CREATE TRIGGER feed_contributions_signals AFTER INSERT ON memory.feed_contributions
    FOR EACH ROW WHEN (NEW.places IS NOT NULL) EXECUTE FUNCTION memory.extend_signal_parts();
CREATE TRIGGER feed_contributions_placed AFTER UPDATE OF places ON memory.feed_contributions
    FOR EACH ROW WHEN (OLD.places IS NULL AND NEW.places IS NOT NULL) EXECUTE FUNCTION memory.extend_signal_parts();
CREATE TRIGGER feed_contributions_read AFTER UPDATE OF card_read_at ON memory.feed_contributions
    FOR EACH ROW WHEN (OLD.card_read_at < NEW.card_read_at) EXECUTE FUNCTION memory.extend_signal_parts();

-- The calling agent proposed its own contribution again from *p_source*. The row stays as it was made, but the page has its
-- words again, or still.
CREATE FUNCTION memory.feed_read_again(p_contribution bigint, p_source bigint) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.feed_contributions AS f
    SET card_read_at = s.read_at, card_source = s.source_id
    FROM memory.sources AS s
    WHERE f.contribution_id = p_contribution AND f.withdrawn_at IS NULL AND s.source_id = p_source
        AND s.read_at > f.card_read_at
        AND f.agent_id = public.lina_current_agent() AND f.holder = public.lina_current_person()
        AND s.agent_id = f.agent_id AND s.holder = f.holder;
$$;

-- Records that p_other is the same announcement as p_card. A later report of either belongs to p_card too.
CREATE FUNCTION memory.feed_card_join(p_request uuid, p_card text, p_other text) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_input jsonb := jsonb_build_object('do', 'join', 'card', p_card, 'other', p_other);
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
    v_card text;
    v_other text;
    v_made bigint;
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    v_card := memory.feed_card_of(p_card);
    v_other := memory.feed_card_of(p_other);
    IF v_card IS NULL OR v_other IS NULL THEN
        RETURN jsonb_build_object('outcome', 'unknown_card');
    END IF;
    IF v_card = v_other THEN
        RETURN jsonb_build_object('outcome', 'same_card');
    END IF;
    -- The ids, and the group of each: not what an earlier join added, or undoing that one would change nothing.
    INSERT INTO memory.feed_card_corrections (holder, kind, card, other, parts)
    SELECT v_person, 'join', v_card, v_other, array_agg(DISTINCT p.part)
    FROM (SELECT unnest(ARRAY[v_card, v_other]) AS part
          UNION ALL
          SELECT i.part FROM memory.feed_card_items(NULL, true) AS i
          WHERE i.grp IN (SELECT n.grp FROM memory.feed_card_items(NULL, true) AS n WHERE n.part IN (v_card, v_other))) AS p
    RETURNING correction_id INTO v_made;
    RETURN memory.feed_finish(v_person, p_request, v_input,
                              jsonb_build_object('correction', v_made, 'card', v_card), false);
END $$;

-- Records that p_contributions of p_card are another announcement, a card of its own that no rule puts back. A later
-- report of their words follows them.
CREATE FUNCTION memory.feed_card_split(p_request uuid, p_card text, p_contributions bigint[]) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_moved bigint[] := ARRAY(SELECT DISTINCT m.id FROM unnest(p_contributions) AS m(id) ORDER BY m.id);
    v_input jsonb := jsonb_build_object('do', 'split', 'card', p_card, 'contributions', v_moved);
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
    v_card text;
    v_held bigint[];
    v_new text := 'card:' || encode(sha256(convert_to(jsonb_build_array('split', v_person, p_request)::text, 'UTF8')), 'hex');
    v_made bigint;
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    v_card := memory.feed_card_of(p_card);
    IF v_card IS NULL THEN
        RETURN jsonb_build_object('outcome', 'unknown_card');
    END IF;
    v_held := ARRAY(SELECT i.contribution_id FROM memory.feed_card_items(NULL, true) AS i WHERE i.card = v_card);
    IF cardinality(v_moved) = 0 OR NOT v_moved <@ v_held THEN
        RETURN jsonb_build_object('outcome', 'not_in_card');
    END IF;
    IF v_held <@ v_moved THEN
        RETURN jsonb_build_object('outcome', 'nothing_left');
    END IF;
    INSERT INTO memory.feed_card_corrections (holder, kind, card, other, parts, contributions)
    VALUES (v_person, 'split', v_card, v_new,
            ARRAY(SELECT DISTINCT i.part FROM memory.feed_card_items(NULL, true) AS i
                  WHERE i.card = v_card AND i.contribution_id <> ALL (v_moved)), v_moved)
    RETURNING correction_id INTO v_made;
    RETURN memory.feed_finish(v_person, p_request, v_input,
                              jsonb_build_object('correction', v_made, 'card', v_new), false);
END $$;

-- Takes one correction back. An undo itself is not undone: the person corrects again.
CREATE FUNCTION memory.feed_card_undo(p_request uuid, p_correction bigint) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_input jsonb := jsonb_build_object('do', 'undo_correction', 'correction', p_correction);
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
    v_row memory.feed_card_corrections%ROWTYPE;
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    SELECT * INTO v_row FROM memory.feed_card_corrections AS c
    WHERE c.correction_id = p_correction AND c.holder = v_person AND c.kind <> 'undo';
    IF NOT FOUND THEN
        RETURN jsonb_build_object('outcome', 'unknown_correction');
    END IF;
    INSERT INTO memory.feed_card_corrections (holder, kind, card, other, undoes)
    VALUES (v_person, 'undo', v_row.card, v_row.other, p_correction)
    ON CONFLICT (undoes) DO NOTHING;
    RETURN memory.feed_finish(v_person, p_request, v_input,
                              jsonb_build_object('correction', p_correction, 'card', v_row.card), false);
END $$;

REVOKE ALL ON FUNCTION memory.forget_card_read(), memory.feed_event_name(text), memory.feed_states(text, text), memory.feed_prices(text),
    memory.feed_card_facts(text, text, date, text, timestamptz), memory.feed_minor_edit_in_place(), memory.set_feed_card(),
    memory.set_feed_card_pages(), memory.feed_label(bigint, text[], text), memory.feed_corrections(),
    memory.feed_fewer_figures(text[], text[]), memory.feed_quote(memory.feed_contributions),
    memory.feed_figures_of_page(text), memory.keep_page_figures(),
    memory.feed_on_page(text[], memory.feed_contributions),
    memory.feed_same_quote(memory.feed_contributions, memory.feed_contributions),
    memory.feed_same_report(memory.feed_contributions, memory.feed_contributions),
    memory.feed_card_items(text, boolean), memory.feed_card_of(text), memory.feed_cards(text, bigint, integer, boolean),
    memory.feed_cover_card(bigint, text, text), memory.keep_signal_parts(),
    memory.feed_news(memory.feed_contributions, bigint[], timestamptz), memory.extend_signal_parts(),
    memory.feed_read_again(bigint, bigint),
    memory.feed_card_join(uuid, text, text), memory.feed_card_split(uuid, text, bigint[]),
    memory.feed_card_undo(uuid, bigint) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_label(bigint, text[], text), memory.feed_read_again(bigint, bigint),
    memory.feed_cards(text, bigint, integer, boolean),
    memory.feed_card_join(uuid, text, text), memory.feed_card_split(uuid, text, bigint[]),
    memory.feed_card_undo(uuid, bigint) TO lina_app;
