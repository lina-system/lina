-- What the person asked LINA not to keep from now on (lina#2323).
-- memory.exclusions holds the scope alone ("studio room number"), for every agent, until the person releases it.
-- talk.withheld holds a value only while the turn that needs it is open. When that turn ends, in whatever way, the
-- same transaction replaces the value in the turn's rows and drops it, so no reader after the turn can find it.
-- Adds tables and functions and rewrites no existing row.
-- Rollback:
--   DROP TRIGGER turns_erase_withheld ON talk.turns; DROP TRIGGER messages_withhold ON talk.messages;
--   DROP FUNCTION talk.erase_withheld_on_settle(), talk.withhold_on_message(), talk.erase_withheld(uuid),
--       talk.withhold_open_turns(), talk.keep_from(bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
--       talk.erase_in_text(text, text[]), talk.erase_in_json(jsonb, text[]),
--       goals.erase_withheld_requests(uuid[], text[]), memory.erase_withheld_sources(bigint[], text[]), memory.exclude(text, bigint, text),
--       memory.release_exclusion(text, bigint, text), memory.states_excluded(text), memory.without_excluded(text, text),
--       memory.excluded_values(text, text), memory.stated_values(text, text), memory.value_pattern(text), memory.is_telling(text);
--   recreate memory.add_line, memory.add_channel_line and memory.remember_line without the exclusion check;
--   DROP TABLE talk.withheld, memory.exclusions.

CREATE TABLE memory.exclusions (
    exclusion_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    scope text NOT NULL CHECK (scope = btrim(scope) AND char_length(scope) BETWEEN 2 AND 80),
    excluded_at timestamptz NOT NULL DEFAULT now(),
    released_at timestamptz
);
CREATE UNIQUE INDEX exclusions_active ON memory.exclusions (holder, memory.fold(scope)) WHERE released_at IS NULL;
CREATE POLICY exclusions_read ON memory.exclusions FOR SELECT TO lina_app USING (true);
SELECT public.lina_apply_holder_rls('memory.exclusions');
REVOKE ALL ON memory.exclusions FROM lina_app;
GRANT SELECT ON memory.exclusions TO lina_app;

CREATE TABLE talk.withheld (
    turn_id uuid NOT NULL REFERENCES talk.turns (turn_id) ON DELETE CASCADE,
    scope text NOT NULL,
    value text NOT NULL CHECK (btrim(value) <> ''),
    PRIMARY KEY (turn_id, scope, value)
);
ALTER TABLE talk.withheld ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON talk.withheld FROM lina_app;

-- Whether a value says enough to be the same thing wherever it stands. "3" or "12" also counts brushes and hours.
CREATE FUNCTION memory.is_telling(value text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN value ~ '[가-힣]' OR char_length(regexp_replace(value, '[^0-9A-Za-z]', '', 'g')) >= 4;

-- The values `content` states for `scope`. A sentence states one when it holds every word of the scope. The value is what
-- the sentence links to the scope: the phrase after "is" or 은/는/이/가, or before "is my ...", up to the end of its
-- clause. A capitalized part after a comma belongs to it ("Flat Rose, Baker Street, London"). Without such a link it is
-- the nearest word with a digit. A long number inside a phrase counts on its own as well.
CREATE FUNCTION memory.stated_values(content text, scope text) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    sentence text;
    word text;
    found_at integer;
    scope_from integer;
    scope_to integer;
    before text;
    rest text;
    clause text;
    phrase text;
    token text;
    stated text[] := '{}';
    digits CONSTANT text := '[0-9A-Za-z#+-]*[0-9][0-9A-Za-z#:./+-]*';
    stops CONSTANT text := '\s+(?:and|but|so|because|which|where|when|how|then|on|in|at|near|for|from|with|by|until|since|please|use|그리고|하지만)\y.*$';
    copula CONSTANT text := '\s*(?:이야|이에요|예요|입니다|이고|이며|이지만|인데|이니까|이다|야|고|며|지만|니까)(?=[\s,]|$).*$';
BEGIN
    FOR sentence IN
        SELECT s FROM regexp_split_to_table(normalize(coalesce(content, ''), NFC), '[\n!?;]+|[.](?=\s|$)') AS s
    LOOP
        scope_from := NULL;
        scope_to := 0;
        FOREACH word IN ARRAY regexp_split_to_array(memory.fold(scope), '\s+') LOOP
            found_at := regexp_instr(sentence, '(?<![0-9A-Za-z가-힣])' || regexp_replace(word, '([^0-9A-Za-z가-힣 ])', '\\\1', 'g')
                || '(?![0-9A-Za-z])', 1, 1, 0, 'i');
            -- Korean writes compounds closed as well as open: 방번호 and 방 번호.
            IF found_at = 0 AND word ~ '[가-힣]' THEN
                found_at := strpos(memory.fold(sentence), word);
            END IF;
            IF found_at = 0 THEN
                scope_to := NULL;
                EXIT;
            END IF;
            scope_from := least(scope_from, found_at);
            scope_to := greatest(scope_to, found_at + char_length(word));
        END LOOP;
        CONTINUE WHEN scope_to IS NULL;

        before := left(sentence, scope_from - 1);
        rest := substr(sentence, scope_to);
        phrase := NULL;
        IF rest ~* '^(?:''s)?\s*(?:(?:is|was|are)\y|[=:])' OR rest ~ '^\s*[은는이가]\s' THEN
            rest := regexp_replace(rest, '^(?:''s)?\s*(?:is|was|are|[=:]|[은는이가])\s*(?:(?:now|still|지금은|지금|이제)\s+)?', '', 'i');
            CONTINUE WHEN rest ~* '^(?:not|\[not kept\])';
            clause := split_part(rest, ',', 1);
            phrase := regexp_replace(regexp_replace(clause, stops, '', 'i'), copula, '');
            IF phrase = clause THEN
                IF rest ~ '[가-힣]' THEN
                    -- No Korean ending closes the phrase, so only a word with a digit is surely the value.
                    phrase := CASE WHEN phrase ~ '^\S*[0-9]' THEN split_part(btrim(phrase), ' ', 1) END;
                ELSE
                    phrase := phrase || coalesce(substring(substr(rest, char_length(clause) + 1)
                        FROM '^((?:,\s*(?:[A-Z][^\s,]*|[0-9][^\s,]*\s+[A-Z][^\s,]*)(?:\s+[A-Z0-9][^\s,]*)*(?=,|\s*$))+)'), '');
                END IF;
            END IF;
        ELSIF before ~* '\S\s+(?:is|was|are|=)\s+(?:(?:my|the|our|his|her|their)\s+)?$' OR before ~ '[가-힣0-9A-Za-z][은는이가]\s+(?:(?:내|제|우리)\s+)?$' THEN
            phrase := regexp_replace(before, '(?:\s+(?:is|was|are|=)|[은는이가])\s+(?:(?:my|the|our|his|her|their|내|제|우리)\s+)?$', '', 'i');
            phrase := regexp_replace(phrase, '^.*(?:,|\s(?:and|but|so|that)\s|:\s)\s*', '', 'i');
            phrase := CASE WHEN phrase ~ '[0-9]' THEN substring(phrase FROM '\S*[0-9].*$')
                ELSE coalesce(substring(phrase FROM '((?:[A-Z][^\s]*\s+)*[A-Z][^\s]*)$'), substring(phrase FROM '\S+$')) END;
        END IF;
        IF coalesce(btrim(phrase), '') = '' THEN
            clause := regexp_replace(ltrim(rest, ', '), ',.*$|' || stops, '', 'i');
            phrase := coalesce(substring(clause FROM digits), substring(rest FROM digits),
                (SELECT substring(t FROM digits) FROM regexp_split_to_table(before, '\s+') WITH ORDINALITY AS s(t, n)
                 WHERE t ~ '[0-9]' AND strpos(memory.fold(scope), memory.fold(t)) = 0 ORDER BY n DESC LIMIT 1));
        END IF;
        phrase := btrim(phrase, E' \t"''()[]“”‘’.:/');
        CONTINUE WHEN coalesce(phrase, '') = '';
        IF phrase !~ '\s' AND phrase ~ '[0-9]' THEN
            stated := stated || rtrim(substring(phrase FROM digits), '.:/+-');
        ELSE
            stated := stated || phrase;
            FOR token IN SELECT rtrim(m[1], '.:/+-') FROM regexp_matches(phrase, '(' || digits || ')', 'g') AS m LOOP
                IF memory.is_telling(token) THEN
                    stated := stated || token;
                END IF;
            END LOOP;
        END IF;
    END LOOP;
    RETURN ARRAY(SELECT DISTINCT v FROM unnest(stated) AS v WHERE btrim(v) <> '');
END $$;

-- A pattern for the places a text writes `value`: `1207` also as `12-07`, never inside `11207`.
CREATE FUNCTION memory.value_pattern(value text) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
RETURN '(?<![0-9A-Za-z])' || CASE
    WHEN value ~ '[0-9]' THEN (
        SELECT string_agg(c, '[^0-9A-Za-z가-힣]{0,2}' ORDER BY n)
        FROM regexp_split_to_table(regexp_replace(value, '[^0-9A-Za-z가-힣]', '', 'g'), '') WITH ORDINALITY AS s(c, n))
    ELSE regexp_replace(regexp_replace(btrim(value), '([^0-9A-Za-z가-힣\s])', '\\\1', 'g'), '\s+', '\\s+', 'g')
END || '(?![0-9A-Za-z])';

CREATE FUNCTION memory.excluded_values(content text, person text) RETURNS TABLE (scope text, value text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.scope, v
    FROM memory.exclusions AS e, unnest(memory.stated_values(content, e.scope)) AS v
    WHERE e.holder = person AND e.released_at IS NULL;
$$;

CREATE FUNCTION memory.states_excluded(content text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM memory.excluded_values(content, public.lina_current_person()));
$$;

CREATE FUNCTION talk.erase_in_json(doc jsonb, withheld text[]) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    CASE jsonb_typeof(doc)
        WHEN 'object' THEN
            RETURN (SELECT coalesce(jsonb_object_agg(key, CASE
                    WHEN key IN ('id', 'uid', 'ref', 'reply_to', 'retry_of') THEN value
                    ELSE talk.erase_in_json(value, withheld) END), '{}')
                FROM jsonb_each(doc));
        WHEN 'array' THEN
            RETURN (SELECT coalesce(jsonb_agg(talk.erase_in_json(value, withheld) ORDER BY n), '[]')
                FROM jsonb_array_elements(doc) WITH ORDINALITY AS a(value, n));
        WHEN 'string' THEN
            RETURN to_jsonb(talk.erase_in_text(doc #>> '{}', withheld));
        WHEN 'number' THEN
            RETURN CASE WHEN doc #>> '{}' = ANY (withheld) AND memory.is_telling(doc #>> '{}')
                THEN to_jsonb('[not kept]'::text) ELSE doc END;
        ELSE
            RETURN doc;
    END CASE;
END $$;

CREATE FUNCTION talk.erase_in_text(body text, withheld text[]) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    value text;
BEGIN
    IF NOT EXISTS (SELECT FROM unnest(withheld) AS w WHERE body ~* memory.value_pattern(w)) THEN
        RETURN body;
    END IF;
    -- A tool's arguments and results are JSON kept as text, and stay JSON.
    IF body ~ '^\s*[\[{]' THEN
        doc := talk.try_jsonb(body);
        IF doc IS NOT NULL THEN
            RETURN talk.erase_in_json(doc, withheld)::text;
        END IF;
    END IF;
    FOREACH value IN ARRAY withheld LOOP
        body := regexp_replace(body, memory.value_pattern(value), '[not kept]', 'gi');
    END LOOP;
    RETURN body;
END $$;

-- What may be kept of a text that serves no turn, such as a to-do or an idea. A value that is not telling goes only from
-- the sentence that states it: "Buy 3 brushes. My room is 3." keeps the brushes. `about` is a text whose values go too,
-- such as the message a reason was written for.
CREATE FUNCTION memory.without_excluded(content text, about text DEFAULT NULL) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(string_agg(talk.erase_in_text(piece[1], ARRAY(
        SELECT v FROM (
            SELECT e.value FROM memory.excluded_values(piece[1], public.lina_current_person()) AS e
            UNION
            SELECT e.value
            FROM memory.excluded_values(concat_ws(E'\n', content, about), public.lina_current_person()) AS e
            WHERE memory.is_telling(e.value)) AS u(v)
        ORDER BY char_length(v) DESC, v)), '' ORDER BY n), content)
    FROM regexp_matches(content, '(?:[^\n!?;.]|[.](?!\s|$))*(?:[\n!?;.]|$)', 'g') WITH ORDINALITY AS p(piece, n);
$$;

-- Notes what a message states of an excluded detail for as long as its turn is open. A `user` row is what a turn was
-- given: the person's words, a quoted or forwarded text, or a goal's digest that repeats them. A tool's row counts when
-- it quotes a value another open turn of the agent withholds, so a search in between carries no copy out.
CREATE FUNCTION talk.withhold_on_message() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM talk.turns AS t WHERE t.turn_id = NEW.turn_id AND t.state IN ('queued', 'running')) THEN
        RETURN NULL;
    END IF;
    IF NEW.role = 'user' THEN
        INSERT INTO talk.withheld (turn_id, scope, value)
        SELECT NEW.turn_id, e.scope, e.value FROM memory.excluded_values(NEW.content, NEW.holder) AS e
        ON CONFLICT DO NOTHING;
    ELSIF NEW.role = 'tool' THEN
        INSERT INTO talk.withheld (turn_id, scope, value)
        SELECT NEW.turn_id, w.scope, w.value
        FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
        WHERE t.agent_id = NEW.agent_id AND t.turn_id <> NEW.turn_id AND NEW.content ~* memory.value_pattern(w.value)
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER messages_withhold AFTER INSERT OR UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (NEW.turn_id IS NOT NULL) EXECUTE FUNCTION talk.withhold_on_message();

-- A new exclusion covers the messages of the turns still open, the one that asks for it among them.
CREATE FUNCTION talk.withhold_open_turns() RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, value)
    SELECT m.turn_id, e.scope, e.value
    FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id),
        memory.excluded_values(m.content, m.holder) AS e
    WHERE t.state IN ('queued', 'running') AND m.role = 'user' AND m.holder = public.lina_current_person()
    ON CONFLICT DO NOTHING;
$$;

-- Values the agent points out because the person's sentence does not name the scope beside them.
CREATE FUNCTION talk.withhold_named(turn uuid, scope text, named text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO talk.withheld (turn_id, scope, value)
    SELECT t.turn_id, withhold_named.scope, v
    FROM talk.turns AS t, unnest(named) AS v
    WHERE t.turn_id = withhold_named.turn AND t.state = 'running' AND t.agent_id = public.lina_current_agent()
        AND EXISTS (SELECT FROM talk.messages AS m WHERE m.turn_id = t.turn_id AND m.role = 'user'
                    AND m.content ~* memory.value_pattern(v))
    ON CONFLICT DO NOTHING;
$$;

CREATE FUNCTION talk.withheld_values(turn uuid) RETURNS TABLE (value text, pattern text, telling boolean)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT w.value, memory.value_pattern(w.value), memory.is_telling(w.value)
    FROM talk.withheld AS w JOIN talk.turns AS t USING (turn_id)
    WHERE w.turn_id = withheld_values.turn AND t.agent_id = public.lina_current_agent();
$$;

-- A page read during the turn that quotes the value goes whole: its passages are offsets into the text.
CREATE FUNCTION memory.erase_withheld_sources(messages bigint[], withheld text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM memory.sources AS s
    WHERE s.message_id = ANY (messages)
        AND EXISTS (SELECT FROM unnest(withheld) AS w
                    WHERE memory.is_telling(w) AND concat_ws(' ', s.origin, s.body) ~* memory.value_pattern(w));
    -- A search or open under way reads again instead of delivering what it already fetched.
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
$$;

-- The owner request ledger copies the request and the answer. A summary cut at 240 characters may end inside a value, so
-- its tail goes too: a written value is at most twice as long as the value itself.
CREATE FUNCTION goals.erase_withheld_requests(turns uuid[], withheld text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE goals.request_ledger AS l
    SET summary = CASE WHEN char_length(l.summary) < 240 THEN talk.erase_in_text(l.summary, withheld)
            ELSE coalesce(nullif(btrim(left(talk.erase_in_text(l.summary, withheld),
                (SELECT -2 * max(char_length(w)) FROM unnest(withheld) AS w))), ''), '[not kept]') END,
        answer_text = talk.erase_in_text(l.answer_text, withheld), result = talk.erase_in_text(l.result, withheld),
        next_action = talk.erase_in_text(l.next_action, withheld),
        blocker_reason = talk.erase_in_text(l.blocker_reason, withheld),
        last_failure_sig = talk.erase_in_text(l.last_failure_sig, withheld),
        end_note = talk.erase_in_text(l.end_note, withheld)
    WHERE l.turn_id = ANY (turns) OR l.answer_turn_id = ANY (turns);
    -- Why intake sent the message here, in a model's words.
    UPDATE public.intake_decisions AS d
    SET reason = talk.erase_in_text(d.reason, withheld), timeline_line = talk.erase_in_text(d.timeline_line, withheld)
    FROM goals.request_ledger AS l
    WHERE l.intake_decision_id = d.decision_id AND l.turn_id = ANY (turns);
$$;

-- Takes the withheld values out of everything the turn wrote. The session's lines go whole, since an engine's stored
-- reasoning cannot be edited: the next turn opens from the message rows.
CREATE FUNCTION talk.erase_withheld(turn uuid) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    -- The longest first, so a value that holds another goes whole.
    gone text[] := ARRAY(SELECT w.value FROM talk.withheld AS w WHERE w.turn_id = erase_withheld.turn
                         GROUP BY w.value ORDER BY char_length(w.value) DESC, w.value);
    telling text[] := ARRAY(SELECT v FROM unnest(gone) WITH ORDINALITY AS g(v, n) WHERE memory.is_telling(v) ORDER BY n);
    ended talk.turns;
BEGIN
    IF cardinality(gone) = 0 THEN
        RETURN;
    END IF;
    SELECT t.* INTO ended FROM talk.turns AS t WHERE t.turn_id = erase_withheld.turn;

    PERFORM memory.erase_withheld_sources(
        ARRAY(SELECT m.message_id FROM talk.messages AS m WHERE m.turn_id = ended.turn_id), gone);
    UPDATE talk.message_parts AS p SET content = talk.erase_in_text(p.content, gone)
    FROM talk.messages AS m WHERE m.message_id = p.message_id AND m.turn_id = ended.turn_id;
    UPDATE talk.messages AS m
    SET content = e.content,
        content_sha256 = encode(sha256(convert_to(e.content, 'UTF8')), 'hex'),
        tool_calls = talk.erase_in_json(m.tool_calls, gone),
        native = talk.erase_in_json(m.native, gone)
    FROM (SELECT o.message_id, talk.erase_in_text(coalesce(o.content, ''), gone) AS content
          FROM talk.messages AS o WHERE o.turn_id = ended.turn_id AND o.forgotten_at IS NULL) AS e
    WHERE m.message_id = e.message_id
        AND (m.content, m.tool_calls, m.native) IS DISTINCT FROM
            (e.content, talk.erase_in_json(m.tool_calls, gone), talk.erase_in_json(m.native, gone));
    DELETE FROM talk.session_lines AS l WHERE l.conversation_id = ended.conversation_id;
    UPDATE talk.conversations AS c SET stale = true WHERE c.conversation_id = ended.conversation_id;

    UPDATE talk.turns AS t SET error = talk.erase_in_text(t.error, gone)
    WHERE t.turn_id = ended.turn_id AND t.error IS NOT NULL;
    UPDATE talk.tool_calls AS c
    SET question = talk.erase_in_json(c.question, gone), answer = talk.erase_in_text(c.answer, gone)
    WHERE c.turn_id = ended.turn_id AND (c.question IS NOT NULL OR c.answer IS NOT NULL);
    UPDATE talk.calculations AS c
    SET inputs = talk.erase_in_json(c.inputs, gone), value = talk.erase_in_text(c.value, gone)
    WHERE c.turn_id = ended.turn_id;
    UPDATE talk.figure_checks AS f
    SET figure = talk.erase_in_text(f.figure, gone), link = talk.erase_in_text(f.link, gone),
        resolved_link = talk.erase_in_text(f.resolved_link, gone),
        answer_value = talk.erase_in_text(f.answer_value, gone),
        source_value = talk.erase_in_text(f.source_value, gone), reason = talk.erase_in_text(f.reason, gone)
    WHERE f.turn_id = ended.turn_id;
    UPDATE talk.notices AS n
    SET data = talk.erase_in_json(n.data, telling), sentence = talk.erase_in_text(n.sentence, telling)
    WHERE n.agent = ended.agent_id AND n.at >= ended.created_at AND cardinality(telling) > 0;
    -- The request of a message that joined the running turn is filed under that message's own id.
    PERFORM goals.erase_withheld_requests(ended.turn_id || ARRAY(
        SELECT substring(m.uid FROM ':([0-9a-f]{32})$')::uuid FROM talk.messages AS m
        WHERE m.turn_id = ended.turn_id AND m.role = 'user' AND m.uid ~ ':[0-9a-f]{32}$'), gone);
    -- A detached job started with the value may still answer with it, and nothing is left to know the value by.
    UPDATE talk.background_jobs AS j
    SET state = CASE WHEN j.state IN ('running', 'observed', 'queued') THEN 'stale' ELSE j.state END,
        label = talk.erase_in_text(j.label, gone), result_text = NULL, error_text = NULL
    WHERE j.origin_turn_id = ended.turn_id;
    DELETE FROM talk.withheld AS w WHERE w.turn_id = ended.turn_id;
END $$;

CREATE FUNCTION talk.erase_withheld_on_settle() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM talk.erase_withheld(NEW.turn_id);
    RETURN NULL;
END $$;
-- Deferred, so it sees every row the closing transaction writes. It covers a stop, a failure and crash recovery alike.
CREATE CONSTRAINT TRIGGER turns_erase_withheld AFTER UPDATE OF state ON talk.turns
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (OLD.state IN ('queued', 'running') AND NEW.state NOT IN ('queued', 'running'))
    EXECUTE FUNCTION talk.erase_withheld_on_settle();

-- The person's current message is the only authority to add or release an exclusion, as it is to forget.
CREATE FUNCTION memory.exclude(scope text, order_message bigint, actor_person text) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    added bigint;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    INSERT INTO memory.exclusions (holder, scope) VALUES (public.lina_current_person(), exclude.scope)
    ON CONFLICT DO NOTHING RETURNING exclusion_id INTO added;
    PERFORM talk.withhold_open_turns();
    RETURN CASE WHEN added IS NULL THEN 'already_excluded' ELSE 'excluded' END;
END $$;

CREATE FUNCTION memory.release_exclusion(scope text, order_message bigint, actor_person text) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    UPDATE memory.exclusions AS e SET released_at = now()
    WHERE e.holder = public.lina_current_person() AND e.released_at IS NULL
        AND memory.fold(e.scope) = memory.fold(release_exclusion.scope);
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    PERFORM talk.keep_from(order_message, release_exclusion.scope);
    RETURN 'released';
END $$;

-- What the releasing message itself states may be kept. Earlier messages of the turn stay withheld.
CREATE FUNCTION talk.keep_from(message bigint, scope text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM talk.withheld AS w USING talk.messages AS m
    WHERE m.message_id = keep_from.message AND w.turn_id = m.turn_id
        AND memory.fold(w.scope) = memory.fold(keep_from.scope)
        AND w.value = ANY (memory.stated_values(m.content, w.scope))
        AND NOT EXISTS (SELECT FROM talk.messages AS o WHERE o.turn_id = m.turn_id AND o.role = 'user'
                        AND o.message_id <> m.message_id AND w.value = ANY (memory.stated_values(o.content, w.scope)));
$$;

-- No agent writes a line that states an excluded detail, whichever source it comes from. The owner's own Brain files are
-- theirs to edit and go through memory.index.
CREATE OR REPLACE FUNCTION memory.add_line(page text, who text, at date, text text, sources bigint[],
        spans bigint[] DEFAULT '{}'::bigint[], use_state text DEFAULT 'used'::text, subject_key text DEFAULT NULL::text)
    RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    IF memory.states_excluded(add_line.text) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                           add_line.spans, add_line.use_state, NULL, NULL, add_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_line.page, add_line.who, add_line.at, add_line.text, add_line.sources, NULL,
                               add_line.spans, add_line.use_state, NULL, written.line_id, add_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $$;

CREATE OR REPLACE FUNCTION memory.add_channel_line(page text, who text, at date, text text, source bigint,
        subject_key text DEFAULT NULL::text)
    RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    written record;
BEGIN
    IF memory.states_excluded(add_channel_line.text) THEN
        RETURN NULL;
    END IF;
    SELECT * INTO written
    FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                           '{}', add_channel_line.source, '{}', 'used', NULL, NULL, add_channel_line.subject_key);
    IF written.outcome = 'similar' THEN
        SELECT * INTO written
        FROM memory.write_line(add_channel_line.page, add_channel_line.who, add_channel_line.at, add_channel_line.text,
                               '{}', add_channel_line.source, '{}', 'used', NULL, written.line_id,
                               add_channel_line.subject_key);
    END IF;
    RETURN CASE WHEN written.outcome = 'added' THEN written.line_id END;
END $$;

CREATE OR REPLACE FUNCTION memory.remember_line(page text, at date, text text, source bigint, replaces bigint,
        keeps bigint, subject_key text DEFAULT NULL::text)
    RETURNS TABLE (outcome text, line_id bigint)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
BEGIN
    IF memory.states_excluded(remember_line.text) THEN
        RETURN QUERY SELECT 'excluded'::text, NULL::bigint;
        RETURN;
    END IF;
    RETURN QUERY SELECT w.outcome, w.line_id
    FROM memory.write_line(remember_line.page, NULL, remember_line.at, remember_line.text,
                           ARRAY[remember_line.source], NULL, '{}', 'used', remember_line.replaces,
                           remember_line.keeps, remember_line.subject_key) AS w;
END $$;

-- The core calls these six. The others run only inside them, a trigger or a line writer, and check no caller.
REVOKE ALL ON FUNCTION memory.stated_values(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    memory.without_excluded(text, text),
    memory.value_pattern(text), memory.is_telling(text), memory.excluded_values(text, text), memory.states_excluded(text),
    memory.erase_withheld_sources(bigint[], text[]), goals.erase_withheld_requests(uuid[], text[]),
    talk.erase_in_json(jsonb, text[]),
    talk.erase_in_text(text, text[]), talk.withhold_on_message(), talk.withhold_open_turns(),
    talk.erase_withheld(uuid), talk.erase_withheld_on_settle(), talk.keep_from(bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.stated_values(text, text), memory.exclude(text, bigint, text),
    memory.release_exclusion(text, bigint, text), talk.withhold_named(uuid, text, text[]), talk.withheld_values(uuid),
    memory.without_excluded(text, text) TO lina_app;
