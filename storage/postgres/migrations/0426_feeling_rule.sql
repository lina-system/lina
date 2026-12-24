-- How openly an agent shows a feeling, once the person has said so in a fixed rule (lina#96, lina#89). The rule is read in
-- place of that one value of the persona's reading (0358), which is made and kept beside it and holds again once the rule is
-- changed, ended or forgotten. No rule recorded before is taken for one about feelings.
-- Rollback: DROP TRIGGER feeling_rule_ended ON memory.standing_rules;
--     DROP FUNCTION world.feeling_rule_ended(), world.set_feeling_rule(uuid, text);
--     drop the two columns of world.agents.

ALTER TABLE world.agents
    ADD COLUMN feeling_rule uuid,
    ADD COLUMN feeling_rule_reveal text CHECK (feeling_rule_reveal IN ('low', 'some', 'high')),
    ADD CONSTRAINT agents_feeling_rule_check CHECK ((feeling_rule IS NULL) = (feeling_rule_reveal IS NULL));

CREATE FUNCTION world.set_feeling_rule(p_rule_id uuid, p_reveal text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE world.agents
    SET feeling_rule = p_rule_id, feeling_rule_reveal = p_reveal
    WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL;
$$;
REVOKE ALL ON FUNCTION world.set_feeling_rule(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.set_feeling_rule(uuid, text) TO lina_app;

-- A changed rule is a new version, and says anew what it means for feelings.
CREATE FUNCTION world.feeling_rule_ended() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE world.agents SET feeling_rule = NULL, feeling_rule_reveal = NULL WHERE feeling_rule = NEW.rule_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION world.feeling_rule_ended() FROM PUBLIC, lina_app;
CREATE TRIGGER feeling_rule_ended
    AFTER UPDATE ON memory.standing_rules
    FOR EACH ROW WHEN (OLD.status = 'active' AND NEW.status <> 'active')
    EXECUTE FUNCTION world.feeling_rule_ended();
