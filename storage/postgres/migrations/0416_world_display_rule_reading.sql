-- One reading of an agent's persona and of the person's fixed rules for that agent (lina#179, lina#89).
-- A reading covers both, so it replaces the last one whole: a withdrawn fixed rule gives way to the persona again.
-- Rollback: DROP FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text);
--     ALTER TABLE world.agents DROP COLUMN mood_strength_cap, DROP COLUMN display_rule_digest;

ALTER TABLE world.agents
    ADD COLUMN mood_strength_cap text
        CHECK (mood_strength_cap IS NULL OR mood_strength_cap IN ('mild', 'moderate', 'strong')),
    ADD COLUMN display_rule_digest text
        CHECK (display_rule_digest IS NULL OR display_rule_digest ~ '^[0-9a-f]{64}$');

CREATE FUNCTION world.bond_set_reading(
    p_digest text,
    p_pace text,
    p_reveal text,
    p_covers text[],
    p_slip_sentence text,
    p_source text,
    p_strength_cap text
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    UPDATE world.agents
    SET mood_pace = NULL,
        display_rule_source = NULL,
        mood_strength_cap = p_strength_cap,
        display_rule_digest = p_digest
    WHERE agent_id = v_agent AND deleted_at IS NULL;
    PERFORM world.bond_set_display_rule(p_pace, p_reveal, p_covers, p_slip_sentence, p_source);
END $$;
REVOKE ALL ON FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.bond_set_reading(text, text, text, text[], text, text, text) TO lina_app;
