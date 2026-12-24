-- An inner note outlives the message it came from (lina#567), as a bond event does since 0384. Forgetting or deleting a
-- message takes only the words quoted from it out of the notes, and out of the receipts that copy their words. Editing a
-- message takes nothing back, and no call withdraws what rests on one. Rows withdrawn before this migration stay withdrawn.
-- The edit trigger of 0376 stays under a name that says what it does: it takes no note and no bond event back, it only
-- stops work on the old text and marks the message to be read again. Nothing sets explicitly_corrected any more; a job that has it still keeps its message from being read again.
-- memory.forget_message_reads still removes the receipts that rest on the message itself.
-- Rollback: ALTER TRIGGER inner_deriver_read_again_on_message_edit ON talk.messages
--         RENAME TO inner_deriver_withdraw_on_message_correction;
--     DROP TRIGGER inner_notes_remove_quotes_on_message_forget ON talk.messages;
--     DROP TRIGGER inner_notes_remove_quotes_on_message_delete ON talk.messages;
--     DROP FUNCTION talk.inner_notes_on_message_gone(), memory.remove_inner_note_quotes(text, text, text),
--         memory.inner_quote_keys(text, boolean);
--     then run the statements of 0370 and 0376 that made the dropped objects, and put its check back in place of
--     inner_notes_lifecycle once no kept note has an empty felt or plain_unsaid.

DROP TRIGGER inner_notes_remove_on_message_forget ON talk.messages;
DROP TRIGGER inner_notes_remove_on_message_delete ON talk.messages;
DROP TRIGGER inner_notes_withdraw_on_message_correction ON talk.messages;
ALTER TRIGGER inner_deriver_withdraw_on_message_correction ON talk.messages RENAME TO inner_deriver_read_again_on_message_edit;
DROP FUNCTION talk.inner_notes_on_message_forget();
DROP FUNCTION talk.inner_notes_on_message_delete();
DROP FUNCTION talk.inner_notes_on_message_correction();
DROP FUNCTION memory.remove_inner_notes_for_message(bigint);
DROP FUNCTION memory.withdraw_inner_notes_for_message(bigint, timestamptz);
DROP FUNCTION memory.withdraw_inner_for_correction(text, bigint, timestamptz);

-- The check of 0370, which had no name of its own, without the rule that felt and plain_unsaid are never empty: a quote
-- may have been all they held. memory.record_inner_note still refuses to write a note with either one empty.
DO $$
DECLARE
    v_name name;
BEGIN
    SELECT c.conname INTO STRICT v_name
    FROM pg_catalog.pg_constraint AS c
    WHERE c.conrelid = 'memory.inner_notes'::regclass
      AND c.contype = 'c'
      AND pg_catalog.pg_get_constraintdef(c.oid) LIKE '%withdrawn_at IS NOT NULL%';
    EXECUTE format('ALTER TABLE memory.inner_notes DROP CONSTRAINT %I', v_name);
END $$;
ALTER TABLE memory.inner_notes ADD CONSTRAINT inner_notes_lifecycle CHECK (
    (
        state = 'held'
        AND NOT let_go
        AND released_at IS NULL
        AND admitted_at IS NULL
        AND admitted_turn_id IS NULL
        AND withdrawn_at IS NULL
    )
    OR (
        state = 'released'
        AND let_go
        AND released_at IS NOT NULL
        AND admitted_at IS NULL
        AND admitted_turn_id IS NULL
        AND withdrawn_at IS NULL
    )
    OR (
        state = 'admitted'
        AND admitted_at IS NOT NULL
        AND admitted_turn_id IS NOT NULL
        AND admission_claim_token IS NULL
        AND withdrawn_at IS NULL
    )
    OR (
        state = 'withdrawn'
        AND felt = ''
        AND plain_unsaid = ''
        AND held = ''
        AND admission_claim_token IS NULL
        AND withdrawn_at IS NOT NULL
    )
);

-- What two texts must have in common before one can quote the other by the rule of 0384: a number, two words with Korean,
-- three words, or the last two words said. It may name more than that rule, never less, so world.bond_without_quotes, which
-- reads the whole message each time, has to run only for the few texts that share a key with it.
CREATE FUNCTION memory.inner_quote_keys(p_text text, p_said boolean) RETURNS text[]
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT array_agg(DISTINCT k.key)
    FROM (
        SELECT s.word, lead(s.word) OVER o AS next, lead(s.word, 2) OVER o AS third
        FROM regexp_split_to_table(
            regexp_replace(lower(normalize(p_text, NFKC)), '[].,!?;:''"()[{}<>*_`~…·–—“”‘’「」『』《》、。-]', ' ', 'g'),
            '[[:space:]]+'
        ) WITH ORDINALITY AS s (word, n)
        WHERE s.word <> ''
        WINDOW o AS (ORDER BY s.n)
    ) AS w, LATERAL (VALUES
        (CASE WHEN w.word ~ '[0-9]{3}' THEN w.word END),
        (CASE WHEN NOT p_said OR w.third IS NULL OR w.word || w.next ~ '[가-힣]' THEN w.word || ' ' || w.next END),
        (CASE WHEN w.next ~ '^[가-힣]{2}' THEN w.word || ' ' || left(w.next, 2) END),
        (w.word || ' ' || w.next || ' ' || w.third)
    ) AS k (key)
    WHERE k.key IS NOT NULL;
$$;
REVOKE ALL ON FUNCTION memory.inner_quote_keys(text, boolean) FROM PUBLIC, lina_app;

-- Looks at every note the agent has for the message's holder, not only one that rests on this message: a note may quote an
-- earlier message of the conversation. Another holder's are about another person. What a quote is, is decided in one place (0384).
CREATE FUNCTION memory.remove_inner_note_quotes(p_agent_id text, p_holder text, p_source text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_said constant jsonb := (
        SELECT jsonb_object_agg(k.key, NULL) FROM unnest(memory.inner_quote_keys(p_source, true)) AS k (key)
    );
BEGIN
    -- The new revision makes an appraisal that has read the old words start again.
    UPDATE memory.inner_notes AS n
    SET felt = q.felt,
        plain_unsaid = q.plain_unsaid,
        held = q.held,
        revision = n.revision + 1
    FROM (
        SELECT o.note_id,
               coalesce(world.bond_without_quotes(o.felt, p_source), '') AS felt,
               coalesce(world.bond_without_quotes(o.plain_unsaid, p_source), '') AS plain_unsaid,
               coalesce(world.bond_without_quotes(o.held, p_source), '') AS held
        FROM memory.inner_notes AS o
        WHERE o.agent_id = p_agent_id AND o.holder = p_holder AND o.state <> 'withdrawn'
          AND v_said ?| memory.inner_quote_keys(concat_ws(E'\n', o.felt, o.plain_unsaid, o.held), false)
    ) AS q
    WHERE n.note_id = q.note_id
      AND (n.felt, n.plain_unsaid, n.held) IS DISTINCT FROM (q.felt, q.plain_unsaid, q.held);

    -- A receipt holds one line for each text of the note. One with no words left goes.
    WITH kept AS (
        SELECT r.turn_id, r.inner_id, r.words AS before, (
            SELECT string_agg(l.line, E'\n' ORDER BY l.n)
            FROM (
                SELECT world.bond_without_quotes(s.line, p_source) AS line, s.n
                FROM string_to_table(r.words, E'\n') WITH ORDINALITY AS s (line, n)
            ) AS l
            WHERE l.line <> ''
        ) AS words
        FROM memory.reads AS r
        WHERE r.agent_id = p_agent_id AND r.holder = p_holder AND r.via = 'inner'
          AND v_said ?| memory.inner_quote_keys(r.words, false)
    ), emptied AS (
        DELETE FROM memory.reads AS r USING kept AS k
        WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words IS NULL
    )
    UPDATE memory.reads AS r
    SET words = k.words
    FROM kept AS k
    WHERE r.via = 'inner' AND r.turn_id = k.turn_id AND r.inner_id = k.inner_id AND k.words <> k.before;
END $$;
REVOKE ALL ON FUNCTION memory.remove_inner_note_quotes(text, text, text) FROM PUBLIC, lina_app;

CREATE FUNCTION talk.inner_notes_on_message_gone() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_inner_note_quotes(OLD.agent_id, OLD.holder, OLD.content);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.inner_notes_on_message_gone() FROM PUBLIC, lina_app;
CREATE TRIGGER inner_notes_remove_quotes_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.inner_notes_on_message_gone();
CREATE TRIGGER inner_notes_remove_quotes_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW
    EXECUTE FUNCTION talk.inner_notes_on_message_gone();
