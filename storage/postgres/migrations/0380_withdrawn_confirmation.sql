-- Forgetting or deleting the message that confirmed an external line withdraws the confirmation (lina#1924). A
-- forgotten message keeps its row, so the ON DELETE SET NULL of memory.lines.confirmed_by never ran for it.
-- Rollback: DROP TRIGGER lines_confirmation_live ON memory.lines;
--     DROP TRIGGER confirmations_withdraw_on_message_delete ON talk.messages;
--     DROP TRIGGER confirmations_withdraw_on_message_forget ON talk.messages;
--     DROP FUNCTION memory.check_confirmation_live(), memory.messages_withdraw_confirmations(),
--         memory.withdraw_confirmations(bigint);
--     The kind 'unconfirmed' stays allowed while rows of memory.line_events hold it.

ALTER TABLE memory.line_events
    DROP CONSTRAINT line_events_kind_check,
    ADD CONSTRAINT line_events_kind_check CHECK (kind IN
        ('added', 'repeated', 'confirmed', 'unconfirmed', 'replaced', 'ended', 'contested', 'refused', 'forgotten'));

-- Takes the confirmation *message* gave from every line it confirmed, whoever reads the line. The triggers of
-- memory.lines drop cached answers and queue the shared refinement file. The page's compiled truth may still say what
-- the line says, on a private page too, so it goes with its restorable versions until the next consolidation.
CREATE FUNCTION memory.withdraw_confirmations(message bigint) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    affected_slug text;
    affected_slugs text[];
BEGIN
    WITH withdrawn AS (
        UPDATE memory.lines SET confirmed_by = NULL WHERE confirmed_by = $1
        RETURNING line_id, page_slug, grade, state
    ), recorded AS (
        INSERT INTO memory.line_events (line_id, kind, sources)
        SELECT line_id, 'unconfirmed', ARRAY[$1] FROM withdrawn
    )
    SELECT array_agg(DISTINCT page_slug ORDER BY page_slug) INTO affected_slugs
    FROM withdrawn
    WHERE page_slug IS NOT NULL AND grade = 'external' AND state IN ('current', 'contested');
    FOREACH affected_slug IN ARRAY coalesce(affected_slugs, '{}') LOOP
        PERFORM memory.clear_compiled_forgotten(affected_slug);
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_confirmations(bigint) FROM PUBLIC;

CREATE FUNCTION memory.messages_withdraw_confirmations() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_confirmations(OLD.message_id);
    RETURN OLD;
END $$;
REVOKE ALL ON FUNCTION memory.messages_withdraw_confirmations() FROM PUBLIC;
CREATE TRIGGER confirmations_withdraw_on_message_forget AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION memory.messages_withdraw_confirmations();
-- Before the delete: the foreign key would clear confirmed_by first and leave nothing to record.
CREATE TRIGGER confirmations_withdraw_on_message_delete BEFORE DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION memory.messages_withdraw_confirmations();

-- A confirmation can read a message as live while another transaction forgets it. The foreign key only checks that the
-- row exists, so the confirming update waits for the forget and is refused.
CREATE FUNCTION memory.check_confirmation_live() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT talk.lock_readable_messages(ARRAY[NEW.confirmed_by], NULL) THEN
        RAISE EXCEPTION 'message % is forgotten and confirms no line', NEW.confirmed_by
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.check_confirmation_live() FROM PUBLIC;
CREATE TRIGGER lines_confirmation_live BEFORE UPDATE OF confirmed_by ON memory.lines
    FOR EACH ROW WHEN (NEW.confirmed_by IS NOT NULL AND NEW.confirmed_by IS DISTINCT FROM OLD.confirmed_by)
    EXECUTE FUNCTION memory.check_confirmation_live();

-- Lines whose confirming message was forgotten before this migration.
SELECT memory.withdraw_confirmations(m.message_id)
FROM talk.messages AS m
WHERE m.forgotten_at IS NOT NULL
    AND EXISTS (SELECT FROM memory.lines AS l WHERE l.confirmed_by = m.message_id);
