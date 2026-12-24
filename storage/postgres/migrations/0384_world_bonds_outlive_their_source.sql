-- A bond event and what it moved outlive the message they came from (lina#179). Forgetting or deleting a message takes
-- only the words quoted from it out of the two phrases of world.bonds. Editing one, or correcting how it was read, takes
-- nothing back. Rows withdrawn before this migration stay withdrawn.
-- Drops the three triggers that withdrew events and every function only they or world.bond_withdraw_for_correction used.
-- Rollback: DROP TRIGGER bonds_remove_quotes_on_message_forget ON talk.messages;
--     DROP TRIGGER bonds_remove_quotes_on_message_delete ON talk.messages;
--     DROP FUNCTION talk.bonds_on_message_gone(), world.bond_remove_quotes(text, text),
--         world.bond_without_quotes(text, text), world.bond_persons(text), memory.inner_note_persons(text);
--     then run the statements of 0358 and 0376 that made the dropped objects. Events kept in the meantime stay active,
--     and quotes removed in the meantime do not come back.

DROP TRIGGER bonds_withdraw_on_message_forget ON talk.messages;
DROP TRIGGER bonds_withdraw_on_message_correction ON talk.messages;
DROP TRIGGER bonds_withdraw_on_message_delete ON talk.messages;
DROP FUNCTION talk.bonds_on_message_forget();
DROP FUNCTION talk.bonds_on_message_correction();
DROP FUNCTION talk.bonds_on_message_delete();
DROP FUNCTION world.bond_withdraw_message_sources(bigint[], timestamptz);
DROP FUNCTION world.bond_withdraw_stale_message_revision(bigint, text, timestamptz);
DROP FUNCTION world.bond_withdraw_for_correction(text, bigint, timestamptz);

-- The phrase without the runs of words copied from p_source, or NULL when nothing else is left. Case, spaces and marks
-- around a word do not matter, and the last word of a run may share only its first two Korean syllables. A run is a quote
-- when it has three words, or two of which at least one is Korean, or is the whole source of two words, or holds a number
-- of three digits or more. A shorter one may be chance. The first line the core writes above a message (`FIRST_LINE` in
-- core/src/talk.rs) is not part of what was said.
CREATE FUNCTION world.bond_without_quotes(p_phrase text, p_source text) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    c_marks constant text := '.,!?;:''"()[]{}<>*_`~…·–—“”‘’「」『』《》、。-';
    v_said constant text := regexp_replace(p_source,
        '^\[LINA (app|routine|goal|note)\] \d{4}-\d\d-\d\d \d\d:\d\d \S+(\n\n|$)', '');
    v_source text;
    v_source_words bigint;
    v_words text[];
    v_folded text[];
    v_quoted boolean[];
    v_run text;
    v_korean boolean;
    v_end integer;
    v_count integer;
BEGIN
    SELECT ' ' || string_agg(w.folded, ' ' ORDER BY w.n) || ' ', count(*)
    INTO v_source, v_source_words
    FROM (
        SELECT btrim(s.word, c_marks) AS folded, s.n
        FROM regexp_split_to_table(lower(normalize(v_said, NFKC)), '[[:space:]]+') WITH ORDINALITY AS s (word, n)
    ) AS w
    WHERE w.folded <> '';
    SELECT array_agg(w.word ORDER BY w.n), array_agg(w.folded ORDER BY w.n), array_agg(false)
    INTO v_words, v_folded, v_quoted
    FROM (
        SELECT s.word, btrim(lower(normalize(s.word, NFKC)), c_marks) AS folded, s.n
        FROM regexp_split_to_table(p_phrase, '[[:space:]]+') WITH ORDINALITY AS s (word, n)
    ) AS w
    WHERE w.folded <> '';
    IF v_source IS NULL OR v_words IS NULL THEN
        RETURN p_phrase;
    END IF;

    LOOP
        FOR v_start IN 1 .. cardinality(v_words) LOOP
            v_run := '';
            v_korean := false;
            v_end := v_start - 1;
            FOR v_next IN v_start .. cardinality(v_words) LOOP
                IF strpos(v_source, v_run || ' ' || v_folded[v_next] || ' ') > 0 THEN
                    v_run := v_run || ' ' || v_folded[v_next];
                    v_korean := v_korean OR v_folded[v_next] ~ '[가-힣]';
                    v_end := v_next;
                    CONTINUE;
                END IF;
                -- Korean joins endings to a word, so the last word of a run may share only its beginning.
                IF v_run <> '' AND v_folded[v_next] ~ '^[가-힣]{2}'
                   AND strpos(v_source, v_run || ' ' || left(v_folded[v_next], 2)) > 0
                THEN
                    v_korean := true;
                    v_end := v_next;
                END IF;
                EXIT;
            END LOOP;
            v_count := v_end - v_start + 1;
            IF v_count >= 3
               OR (v_count = 2 AND (v_source_words = 2 OR v_korean))
               OR v_run ~ '[0-9]{3}'
            THEN
                FOR v_next IN v_start .. v_end LOOP
                    v_quoted[v_next] := true;
                END LOOP;
            END IF;
        END LOOP;

        IF NOT (true = ANY (v_quoted)) THEN
            RETURN p_phrase;
        END IF;
        -- What is left may join into another quote. Each round takes a word out, so this ends.
        SELECT string_agg(w.word, ' ' ORDER BY w.n), array_agg(w.word ORDER BY w.n), array_agg(w.folded ORDER BY w.n),
            array_agg(false)
        INTO p_phrase, v_words, v_folded, v_quoted
        FROM unnest(v_words, v_folded, v_quoted) WITH ORDINALITY AS w (word, folded, quoted, n)
        WHERE NOT w.quoted;
        IF p_phrase IS NULL THEN
            RETURN NULL;
        END IF;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION world.bond_without_quotes(text, text) FROM PUBLIC, lina_app;

-- Looks at every phrase the agent holds, not only one that rests on this message: a phrase may quote an earlier message
-- of the conversation. The caller holds the lock of world.bond_apply_event for each person of the agent.
CREATE FUNCTION world.bond_remove_quotes(p_agent_id text, p_source text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- The new revision makes an appraisal that has read the old phrase start again.
    UPDATE world.bonds
    SET mood_about = world.bond_without_quotes(mood_about, p_source),
        mood_expected = world.bond_without_quotes(mood_expected, p_source),
        revision = revision + 1,
        updated_at = now()
    WHERE agent_id = p_agent_id
      AND num_nonnulls(mood_about, mood_expected) > 0
      AND (
          world.bond_without_quotes(mood_about, p_source) IS DISTINCT FROM mood_about
          OR world.bond_without_quotes(mood_expected, p_source) IS DISTINCT FROM mood_expected
      );
END $$;
REVOKE ALL ON FUNCTION world.bond_remove_quotes(text, text) FROM PUBLIC, lina_app;

CREATE FUNCTION world.bond_persons(p_agent_id text) RETURNS SETOF text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT person_id FROM world.bonds WHERE agent_id = p_agent_id;
$$;
REVOKE ALL ON FUNCTION world.bond_persons(text) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.inner_note_persons(p_agent_id text) RETURNS SETOF text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT DISTINCT person_id FROM memory.inner_notes WHERE agent_id = p_agent_id;
$$;
REVOKE ALL ON FUNCTION memory.inner_note_persons(text) FROM PUBLIC, lina_app;

-- An appraisal that has read a phrase or an inner note takes the lock of world.bond_apply_event, compares the revisions it
-- read and stores new words. So a message that goes takes that lock for every person the agent has either of, with or
-- without a phrase: the appraisal then waits and finds the new revision, or has ended before the words are looked for.
-- Triggers of one event fire by name, so bonds_* take the lock before inner_notes_* change the notes, on a forget and on a
-- delete. The lock comes after the message rows as in an appraisal: a forget of several messages locks them all before it
-- changes the first (core/src/memory/forget.rs).
CREATE FUNCTION talk.bonds_on_message_gone() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text;
BEGIN
    FOR v_person IN
        SELECT p.person_id FROM world.bond_persons(OLD.agent_id) AS p (person_id)
        UNION
        SELECT p.person_id FROM memory.inner_note_persons(OLD.agent_id) AS p (person_id)
        ORDER BY person_id
    LOOP
        PERFORM pg_advisory_xact_lock(hashtextextended(OLD.agent_id || E'\x1f' || v_person, 179));
    END LOOP;
    PERFORM world.bond_remove_quotes(OLD.agent_id, OLD.content);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.bonds_on_message_gone() FROM PUBLIC, lina_app;
CREATE TRIGGER bonds_remove_quotes_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.bonds_on_message_gone();
CREATE TRIGGER bonds_remove_quotes_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    EXECUTE FUNCTION talk.bonds_on_message_gone();
