-- Cards of the information feed (lina#818): one announcement and its change, from every report of it that a person may
-- read. feed_contributions.card is a key made of what the report itself says and of nothing else. Reports with one key
-- are one card, and memory.feed_card_items puts keys together at read time, among the reports this reader may read, where
-- one quotes more or less of the other's words or says the same with fewer figures. It decides from the whole set, never
-- from the order of arrival. Existing rows get their key here; no other value changes. A person corrects a grouping with
-- a recorded join or split, which holds for that person only and changes no contribution.
-- memory.feed_target_state is that of 0381, except that an item is a card.
-- Rollback, after memory.feed_target_state got its body of 0381 back:
--   DROP TRIGGER feed_feedback_parts ON memory.feed_feedback;
--   DROP TRIGGER feed_contributions_signals ON memory.feed_contributions;
--   DROP TRIGGER feed_contributions_card ON memory.feed_contributions;
--   DROP FUNCTION memory.feed_card_undo(uuid, bigint), memory.feed_card_split(uuid, text, bigint[]),
--       memory.feed_card_join(uuid, text, text), memory.keep_signal_parts(), memory.extend_signal_parts(),
--       memory.feed_cards(text, bigint, integer, boolean), memory.feed_card_of(text), memory.feed_card_items(text),
--       memory.feed_same_report(date, text[], bigint, text[], bigint), memory.feed_same_quote(bigint, bigint),
--       memory.feed_fewer_figures(text[], text[]), memory.feed_corrections(), memory.feed_label(bigint, text[], text);
--   DROP TABLE memory.feed_signal_parts, memory.feed_card_corrections, memory.feed_item_labels;
--   ALTER TABLE memory.feed_contributions DROP COLUMN card, DROP COLUMN card_event, DROP COLUMN card_edition,
--       DROP COLUMN card_figures;
--   DROP FUNCTION memory.set_feed_card(), memory.feed_minor_edit_in_place(),
--       memory.feed_card_facts(text, text, date, text, timestamptz), memory.feed_event_name(text);

-- An event's name as reports of it are matched: without quotation marks, "the" before it and a year that stands alone.
CREATE FUNCTION memory.feed_event_name(event text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(nullif(regexp_replace(btrim(regexp_replace(regexp_replace(
            translate(memory.feed_plain(event), '"「」『』《》〈〉«»', ''),
            '(?:^|\s)(?:19|20)\d{2}년?(?=\s|$)', ' ', 'g'), '\s+', ' ', 'g'), ' .,:;'''), '^the ', ''), ''),
        memory.feed_plain(event));
$$;

-- What a report says, as cards compare it. *event* is the event's name. *edition* tells an event from its next one: the
-- year in its name, else of its day, else of the read. *figures* are the dates, times and numbers the passage gives beside
-- them. *card* is the key of all that and the change. Two reports without a further figure may be about two events of one
-- name, or two changes of one event, so then the key takes their words.
CREATE FUNCTION memory.feed_card_facts(p_event text, p_change text, p_event_on date, p_passage text, p_read_at timestamptz)
    RETURNS TABLE (card text, event text, edition text, figures text[])
    LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    -- Materialized: reading the figures is slow, and an inlined query would read them again for each figure.
    WITH said AS MATERIALIZED (
        SELECT memory.feed_figures(p_passage) AS figures, memory.feed_figures(p_event) AS named,
            substring(memory.feed_plain(p_event) FROM '(?:^|\s)((?:19|20)\d{2})년?(?=\s|$)') AS named_year,
            extract(year FROM p_event_on)::text AS event_year,
            '~' || extract(month FROM p_event_on) || '-' || extract(day FROM p_event_on) || '~' AS event_day
    ), facts AS MATERIALIZED (
        SELECT memory.feed_event_name(p_event) AS event,
            coalesce(s.named_year, s.event_year, extract(year FROM p_read_at AT TIME ZONE 'UTC')::text) AS edition,
            ARRAY(
                SELECT f.figure FROM unnest(s.figures) AS f(figure)
                -- Not the marks of a month or its year, a year written with a date, or what the event's name holds.
                WHERE f.figure !~ '^~\d+-0'
                    AND f.figure IS DISTINCT FROM s.event_year AND f.figure IS DISTINCT FROM s.named_year
                    AND f.figure IS DISTINCT FROM s.event_day
                    AND f.figure <> ALL (s.named)
                    AND NOT EXISTS (SELECT FROM unnest(s.figures) AS y(mark)
                                    WHERE y.mark ~ ('^~\d+-0-' || f.figure || '~$'))
                ORDER BY f.figure COLLATE "C") AS figures
        FROM said AS s
    )
    SELECT 'card:' || encode(sha256(convert_to(jsonb_build_array(f.event, f.edition, p_event_on, p_change,
        CASE WHEN cardinality(f.figures) > 0
                  AND (p_event_on IS NOT NULL OR EXISTS (SELECT FROM unnest(f.figures) AS d(day) WHERE d.day ~ '^~\d+-\d+~$'))
             THEN to_jsonb(f.figures)
             ELSE to_jsonb(btrim(regexp_replace(memory.feed_plain(p_passage) COLLATE "C", '[[:punct:]\s]+', ' ', 'g'))) END
        )::text, 'UTF8')), 'hex'), f.event, f.edition, f.figures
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
    ADD COLUMN card_figures text[];
UPDATE memory.feed_contributions AS f
SET (card, card_event, card_edition, card_figures) = (
    SELECT c.card, c.event, c.edition, c.figures
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL memory.feed_card_facts(f.event, f.change, f.event_on,
        substr(s.body, p.start_char + 1, p.end_char - p.start_char), f.read_at) AS c
    WHERE p.span_id = f.span_id);
ALTER TABLE memory.feed_contributions
    ALTER COLUMN card SET NOT NULL,
    ALTER COLUMN card_event SET NOT NULL,
    ALTER COLUMN card_edition SET NOT NULL,
    ALTER COLUMN card_figures SET NOT NULL;

-- A trigger, so that no way of adding a contribution can leave the card out.
CREATE FUNCTION memory.set_feed_card() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    SELECT c.card, c.event, c.edition, c.figures
    INTO NEW.card, NEW.card_event, NEW.card_edition, NEW.card_figures
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL memory.feed_card_facts(NEW.event, NEW.change, NEW.event_on,
        substr(s.body, p.start_char + 1, p.end_char - p.start_char), NEW.read_at) AS c
    WHERE p.span_id = NEW.span_id;
    RETURN NEW;
END $$;
CREATE TRIGGER feed_contributions_card BEFORE INSERT ON memory.feed_contributions
    FOR EACH ROW EXECUTE FUNCTION memory.set_feed_card();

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
-- an extra show is news. Provisional, with memory.feed_same_quote: how far reports may differ and still share a card.
CREATE FUNCTION memory.feed_fewer_figures(p_one text[], p_two text[]) RETURNS boolean
    LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    a_time constant text := '^\d+:\d\d$';
    a_day constant text := '^~\d+-\d+~$';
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

-- Whether one of two reports only quotes more of the same words. The longer quote must stand on the page of the shorter:
-- what a page added or changed since is news.
CREATE FUNCTION memory.feed_same_quote(p_one bigint, p_two bigint) RETURNS boolean
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_one record;
    v_two record;
BEGIN
    SELECT substr(s.body, p.start_char + 1, p.end_char - p.start_char) AS text, s.body INTO v_one
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id) WHERE p.span_id = p_one;
    SELECT substr(s.body, p.start_char + 1, p.end_char - p.start_char) AS text, s.body INTO v_two
    FROM memory.spans AS p JOIN memory.sources AS s USING (source_id) WHERE p.span_id = p_two;
    -- The pages first: that is the cheaper test.
    RETURN coalesce((strpos(v_one.body, v_two.text) > 0
                     AND strpos(memory.feed_plain(v_two.text), memory.feed_plain(v_one.text)) > 0)
                 OR (strpos(v_two.body, v_one.text) > 0
                     AND strpos(memory.feed_plain(v_one.text), memory.feed_plain(v_two.text)) > 0), false);
END $$;

-- Whether two reports of one event name, edition, day and change belong on one card.
CREATE FUNCTION memory.feed_same_report(p_day date, p_figures text[], p_span bigint, p_others text[], p_other_span bigint)
    RETURNS boolean
    LANGUAGE plpgsql STABLE SECURITY DEFINER COST 10000 SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RETURN (p_day IS NOT NULL AND memory.feed_fewer_figures(p_figures, p_others))
        OR memory.feed_same_quote(p_span, p_other_span);
END $$;

-- Every contribution the current person may read, with its card. *part* is its own key, or the card a split gave it.
-- *grp* puts together the parts of which each fits every other. A part that fits two which do not fit each other is
-- uncertain and stays alone. *joins* are the person's joins behind the card, whose id is that of the latest one, else the
-- least of its parts: the same for the same reports in any order. With p_event only the reports of that event, and then
-- only *part* and *grp* are complete.
-- What an excluded source brought is left out, by address or by the publisher's name. An excluded topic takes the whole
-- card, whichever agent named the topic: also when an event has that name. It answers for the person and is no function of
-- the app's: feed_cards refuses an agent.
CREATE FUNCTION memory.feed_card_items(p_event text)
    RETURNS TABLE (contribution_id bigint, part text, grp text, card text, joins bigint[], event_name text, change text,
                   event_on date, read_at timestamptz)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE excluded AS MATERIALIZED (
        SELECT f.target_kind AS kind, f.target_key AS key, memory.feed_plain(f.target_key) AS plain
        FROM memory.feed_standing(public.lina_current_person()) AS f
        WHERE f.signal = 'exclude'
    ), corrections AS MATERIALIZED (
        SELECT * FROM memory.feed_corrections()
    ), apart AS MATERIALIZED (
        SELECT DISTINCT ON (m.id) m.id, c.other AS card
        FROM corrections AS c CROSS JOIN LATERAL unnest(c.contributions) AS m(id)
        ORDER BY m.id, c.correction_id DESC
    ), items AS MATERIALIZED (
        SELECT f.contribution_id, coalesce(a.card, f.card) AS part, a.card IS NOT NULL AS split, f.card_event,
            f.card_edition, f.card_figures, f.span_id, f.change, f.event_on, f.read_at,
            EXISTS (SELECT FROM excluded AS x
                    WHERE x.kind = 'topic' AND (x.key = ANY (l.topics)
                        OR x.plain IN (memory.feed_plain(f.event), f.card_event))) AS off_topic
        FROM memory.feed_contributions AS f
        LEFT JOIN memory.feed_item_labels AS l USING (contribution_id)
        LEFT JOIN apart AS a ON a.id = f.contribution_id
        WHERE f.holder = ANY ((SELECT public.lina_current_holders())::text[]) AND f.withdrawn_at IS NULL
            AND (p_event IS NULL OR f.card_event = p_event)
            AND NOT EXISTS (SELECT FROM excluded AS x CROSS JOIN LATERAL unnest(f.places || l.publisher) AS p(key)
                            WHERE x.kind = 'source' AND memory.feed_covers('source', x.key, p.key))
    ), fits AS MATERIALIZED (
        SELECT DISTINCT a.part AS one, b.part AS two
        FROM items AS a
        JOIN items AS b ON b.card_event = a.card_event AND b.card_edition = a.card_edition AND b.change = a.change
            AND b.part > a.part AND b.event_on IS NOT DISTINCT FROM a.event_on
        WHERE NOT a.split AND NOT b.split
            AND memory.feed_same_report(a.event_on, a.card_figures, a.span_id, b.card_figures, b.span_id)
    ), pairs AS MATERIALIZED (
        SELECT f.one, f.two FROM fits AS f UNION ALL SELECT f.two, f.one FROM fits AS f
    ), unsure AS MATERIALIZED (
        SELECT DISTINCT a.one AS part
        FROM pairs AS a JOIN pairs AS b ON b.one = a.one AND b.two > a.two
        WHERE NOT EXISTS (SELECT FROM fits AS f WHERE f.one = a.two AND f.two = b.two)
    ), sure AS MATERIALIZED (
        SELECT p.one, min(p.two) AS two FROM pairs AS p
        WHERE p.one NOT IN (SELECT u.part FROM unsure AS u) AND p.two NOT IN (SELECT u.part FROM unsure AS u)
        GROUP BY p.one
    ), grouped AS MATERIALIZED (
        SELECT i.part, least(i.part, s.two) AS grp
        FROM (SELECT DISTINCT n.part FROM items AS n) AS i LEFT JOIN sure AS s ON s.one = i.part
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
    FROM (SELECT n.*, g.grp, coalesce(r.card, g.grp) AS card, coalesce(r.joins, '{}') AS joins,
              bool_or(n.off_topic) OVER (PARTITION BY coalesce(r.card, g.grp)) AS card_off
          FROM items AS n JOIN grouped AS g USING (part) LEFT JOIN rooted AS r USING (grp)) AS i
    WHERE NOT i.card_off;
$$;

-- The card an id opens now. Every key of a card opens it, so an id the person saw stays good when the card gets another
-- one. So does the key of a joined part, that of a report since split out, which opens what stayed, and that of a report
-- since taken back if one card still fits it. NULL: none.
CREATE FUNCTION memory.feed_card_of(p_id text) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH items AS MATERIALIZED (
        SELECT * FROM memory.feed_card_items(NULL)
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
             AND memory.feed_same_report(gone.event_on, gone.card_figures, gone.span_id, f.card_figures, f.span_id)
         HAVING count(DISTINCT i.card) = 1));
$$;

-- The current person's cards with the contributions each rests on: one row for each, and first the one whose words the
-- card shows. *place* orders the cards, the latest contribution first, and is the p_before of the next page. With p_card
-- the card that id opens, hidden or not. Otherwise the hidden cards or the others. A signal counts for a card when it
-- covers one of its parts. Hiding must cover every part of a group, so that no news is hidden with an old report; in a
-- joined card one hidden group is enough. *linked* names the person's other cards on an event of the same name; *unsure*
-- marks one of the same change and day, which may be the same.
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
        FROM memory.feed_card_items(NULL) AS i
    ), hidden AS MATERIALIZED (
        SELECT DISTINCT g.card
        FROM (SELECT i.card, bool_and(i.part IN (SELECT s.part FROM said AS s WHERE s.signal = 'hide')) AS whole
              FROM items AS i GROUP BY i.card, i.grp) AS g
        WHERE g.whole
    ), given AS MATERIALIZED (
        SELECT DISTINCT i.card, s.feedback_id, s.signal
        FROM items AS i JOIN said AS s USING (part)
        WHERE s.signal <> 'hide' OR i.card IN (SELECT h.card FROM hidden AS h)
    ), heads AS MATERIALIZED (
        SELECT i.card, i.change, i.event_on, i.place, i.joins, i.card IN (SELECT h.card FROM hidden AS h) AS hidden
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
                        'unsure', h.change = p.change AND h.event_on IS NOT DISTINCT FROM p.event_on) ORDER BY h.place),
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

-- A signal on a card covers every part the card has now.
CREATE FUNCTION memory.keep_signal_parts() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_card text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.feed_signal_parts ' || NEW.holder, 0));
    v_card := memory.feed_card_of(NEW.target_key);
    INSERT INTO memory.feed_signal_parts (feedback_id, part, holder)
    SELECT NEW.feedback_id, NEW.target_key, NEW.holder
    UNION
    SELECT NEW.feedback_id, i.part, NEW.holder
    FROM memory.feed_card_items(NULL) AS i WHERE i.card = v_card;
    RETURN NULL;
END $$;
CREATE TRIGGER feed_feedback_parts AFTER INSERT ON memory.feed_feedback
    FOR EACH ROW WHEN (NEW.target_kind = 'item' AND NEW.signal <> 'undo') EXECUTE FUNCTION memory.keep_signal_parts();

-- A new report in a group that a signal covers whole is covered too, for each person who may read it, also through a
-- group. The writer learns nothing of it. The lock makes reports that arrive at once take turns: of two that conflict,
-- only the first may join a hidden card. A person without signals on cards needs no turn.
CREATE FUNCTION memory.extend_signal_parts() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_writer text := coalesce(current_setting('lina.holder', true), '');
    v_person text;
BEGIN
    FOR v_person IN
        SELECT DISTINCT p.holder FROM memory.feed_signal_parts AS p
        WHERE p.holder = NEW.holder OR NEW.holder LIKE 'group:%'
        ORDER BY p.holder
    LOOP
        -- The cards of that person, as they see them.
        PERFORM set_config('lina.holder', v_person, true);
        CONTINUE WHEN NEW.holder <> ALL (public.lina_current_holders());
        PERFORM pg_advisory_xact_lock(hashtextextended('memory.feed_signal_parts ' || v_person, 0));
        WITH items AS MATERIALIZED (
            SELECT i.contribution_id, i.part, i.grp FROM memory.feed_card_items(NEW.card_event) AS i
        ), others AS MATERIALIZED (
            SELECT DISTINCT i.part FROM items AS i
            WHERE i.part <> NEW.card
                AND i.grp = (SELECT n.grp FROM items AS n WHERE n.contribution_id = NEW.contribution_id)
        )
        INSERT INTO memory.feed_signal_parts (feedback_id, part, holder)
        SELECT p.feedback_id, NEW.card, v_person
        FROM others AS o JOIN memory.feed_signal_parts AS p ON p.part = o.part AND p.holder = v_person
        GROUP BY p.feedback_id
        HAVING count(*) = (SELECT count(*) FROM others)
        ON CONFLICT DO NOTHING;
    END LOOP;
    PERFORM set_config('lina.holder', v_writer, true);
    RETURN NULL;
END $$;
CREATE TRIGGER feed_contributions_signals AFTER INSERT ON memory.feed_contributions
    FOR EACH ROW EXECUTE FUNCTION memory.extend_signal_parts();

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
          SELECT i.part FROM memory.feed_card_items(NULL) AS i
          WHERE i.grp IN (SELECT n.grp FROM memory.feed_card_items(NULL) AS n WHERE n.part IN (v_card, v_other))) AS p
    RETURNING correction_id INTO v_made;
    RETURN memory.feed_finish(v_person, p_request, v_input,
                              jsonb_build_object('correction', v_made, 'card', v_card), false);
END $$;

-- Records that p_contributions of p_card are another announcement, a card of its own that no rule puts back. A later
-- report goes by its own key.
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
    v_held := ARRAY(SELECT i.contribution_id FROM memory.feed_card_items(NULL) AS i WHERE i.card = v_card);
    IF cardinality(v_moved) = 0 OR NOT v_moved <@ v_held THEN
        RETURN jsonb_build_object('outcome', 'not_in_card');
    END IF;
    IF v_held <@ v_moved THEN
        RETURN jsonb_build_object('outcome', 'nothing_left');
    END IF;
    INSERT INTO memory.feed_card_corrections (holder, kind, card, other, parts, contributions)
    VALUES (v_person, 'split', v_card, v_new,
            ARRAY(SELECT DISTINCT i.part FROM memory.feed_card_items(NULL) AS i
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

REVOKE ALL ON FUNCTION memory.feed_event_name(text), memory.feed_card_facts(text, text, date, text, timestamptz),
    memory.feed_minor_edit_in_place(), memory.set_feed_card(), memory.feed_label(bigint, text[], text),
    memory.feed_corrections(), memory.feed_fewer_figures(text[], text[]), memory.feed_same_quote(bigint, bigint),
    memory.feed_same_report(date, text[], bigint, text[], bigint), memory.feed_card_items(text), memory.feed_card_of(text),
    memory.feed_cards(text, bigint, integer, boolean), memory.keep_signal_parts(), memory.extend_signal_parts(),
    memory.feed_card_join(uuid, text, text), memory.feed_card_split(uuid, text, bigint[]),
    memory.feed_card_undo(uuid, bigint) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_label(bigint, text[], text), memory.feed_cards(text, bigint, integer, boolean),
    memory.feed_card_join(uuid, text, text), memory.feed_card_split(uuid, text, bigint[]),
    memory.feed_card_undo(uuid, bigint) TO lina_app;
