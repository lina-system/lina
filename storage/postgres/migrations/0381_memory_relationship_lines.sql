-- The one sentence an agent wrote about how it and the person have been lately (lina#179), with the digest of the
-- relationship memory it was written from. It rests on the agent's own page about the person, so any change to that page
-- or to its lines erases it in the same transaction, whichever function makes the change.
-- Rollback: DROP TRIGGER relationship_line_drop_on_page ON memory.pages;
--     DROP TRIGGER relationship_line_drop_on_line_change ON memory.lines;
--     DROP TRIGGER relationship_line_drop_on_line ON memory.lines;
--     DROP FUNCTION memory.drop_relationship_line_of_page(), memory.drop_relationship_line_of_line(),
--         memory.set_relationship_line(text, text), memory.hold_relationship_memory();
--     DROP TABLE memory.relationship_lines;

CREATE TABLE memory.relationship_lines (
    page_slug text PRIMARY KEY REFERENCES memory.pages (slug) ON UPDATE CASCADE ON DELETE CASCADE,
    agent_id text NOT NULL,
    holder text NOT NULL CHECK (public.lina_valid_holder(holder)),
    line text NOT NULL CHECK (btrim(line) <> ''),
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$')
);
SELECT public.lina_apply_holder_rls('memory.relationship_lines'::regclass);
REVOKE ALL ON memory.relationship_lines FROM PUBLIC, lina_app;
GRANT SELECT ON memory.relationship_lines TO lina_app;

-- Keeps the calling agent's page about the person and its lines from changing until the transaction ends. False when
-- another transaction is changing them: it never waits, so it cannot deadlock with a forget. FOR UPDATE on the page also
-- stops a new line, whose foreign key locks the page: one not committed yet makes this false, and a later one waits for
-- the sentence and then erases it.
CREATE FUNCTION memory.hold_relationship_memory() RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_page text;
BEGIN
    SELECT p.slug INTO v_page FROM memory.pages AS p
    WHERE p.person = 'owner' AND p.agent_id = public.lina_current_agent() AND p.holder = public.lina_current_person()
    FOR UPDATE NOWAIT;
    PERFORM FROM memory.lines AS l WHERE l.page_slug = v_page FOR SHARE NOWAIT;
    RETURN true;
EXCEPTION WHEN lock_not_available THEN
    RETURN false;
END $$;
REVOKE ALL ON FUNCTION memory.hold_relationship_memory() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.hold_relationship_memory() TO lina_app;

CREATE FUNCTION memory.set_relationship_line(p_line text, p_digest text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO memory.relationship_lines (page_slug, agent_id, holder, line, digest)
    SELECT p.slug, p.agent_id, p.holder, p_line, p_digest FROM memory.pages AS p
    WHERE p.person = 'owner' AND p.agent_id = public.lina_current_agent() AND p.holder = public.lina_current_person()
    ON CONFLICT (page_slug) DO UPDATE SET line = EXCLUDED.line, digest = EXCLUDED.digest
$$;
REVOKE ALL ON FUNCTION memory.set_relationship_line(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.set_relationship_line(text, text) TO lina_app;

CREATE FUNCTION memory.drop_relationship_line_of_line() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP <> 'INSERT' THEN
        DELETE FROM memory.relationship_lines WHERE page_slug = OLD.page_slug;
    END IF;
    IF TG_OP <> 'DELETE' THEN
        DELETE FROM memory.relationship_lines WHERE page_slug = NEW.page_slug;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.drop_relationship_line_of_line() FROM PUBLIC;
CREATE TRIGGER relationship_line_drop_on_line AFTER INSERT OR DELETE ON memory.lines
    FOR EACH ROW EXECUTE FUNCTION memory.drop_relationship_line_of_line();
-- Marking a line as used says nothing new about the pair, so only what the card shows counts.
CREATE TRIGGER relationship_line_drop_on_line_change AFTER UPDATE ON memory.lines
    FOR EACH ROW WHEN (
        (OLD.page_slug, OLD.text, OLD.at, OLD.grade, OLD.state, OLD.contested_with, OLD.confirmed)
        IS DISTINCT FROM (NEW.page_slug, NEW.text, NEW.at, NEW.grade, NEW.state, NEW.contested_with, NEW.confirmed)
    ) EXECUTE FUNCTION memory.drop_relationship_line_of_line();

-- A deleted page takes its sentence by the foreign key.
CREATE FUNCTION memory.drop_relationship_line_of_page() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.relationship_lines WHERE page_slug = NEW.slug;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.drop_relationship_line_of_page() FROM PUBLIC;
CREATE TRIGGER relationship_line_drop_on_page AFTER UPDATE ON memory.pages
    FOR EACH ROW WHEN (
        (OLD.compiled_truth, OLD.person, OLD.agent_id, OLD.holder)
        IS DISTINCT FROM (NEW.compiled_truth, NEW.person, NEW.agent_id, NEW.holder)
    ) EXECUTE FUNCTION memory.drop_relationship_line_of_page();
