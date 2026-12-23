-- The one sentence an agent wrote about how it and the person have been lately (lina#179), with the digest of the
-- relationship memory it was written from: a read shows it only while that memory is unchanged.
-- Rollback: DROP FUNCTION world.bond_set_relationship_line(text, text);
--     ALTER TABLE world.agents DROP COLUMN relationship_line, DROP COLUMN relationship_digest;

ALTER TABLE world.agents
    ADD COLUMN relationship_line text CHECK (relationship_line IS NULL OR btrim(relationship_line) <> ''),
    ADD COLUMN relationship_digest text
        CHECK (relationship_digest IS NULL OR relationship_digest ~ '^[0-9a-f]{64}$');

CREATE FUNCTION world.bond_set_relationship_line(p_line text, p_digest text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE world.agents SET relationship_line = p_line, relationship_digest = p_digest
    WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL
$$;
REVOKE ALL ON FUNCTION world.bond_set_relationship_line(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_set_relationship_line(text, text) TO lina_app;
