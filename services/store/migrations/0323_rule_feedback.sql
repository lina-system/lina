-- A button has a decision, not a quotation. Work corrections have exactly one source message.
ALTER TABLE memory.corrections
    ALTER COLUMN message_uid DROP NOT NULL,
    ALTER COLUMN said DROP NOT NULL,
    ADD COLUMN decision_id bigint UNIQUE,
    ADD COLUMN reason_uid text,
    ADD CONSTRAINT correction_source CHECK (CASE WHEN about = 'card'
        THEN decision_id IS NOT NULL AND message_uid IS NULL AND said IS NULL
        ELSE decision_id IS NULL AND message_uid IS NOT NULL AND said IS NOT NULL END);
CREATE UNIQUE INDEX corrections_work_message ON memory.corrections(agent_id, message_uid) WHERE about = 'work';

-- Decisions are permanent (0281). Check the answer itself, including who declined and where.
CREATE FUNCTION memory.check_decline() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.decision_id IS DISTINCT FROM NEW.decision_id THEN
        RAISE EXCEPTION 'a correction keeps its original decision' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.about = 'card' AND NOT EXISTS (
        SELECT FROM permissions.decisions d
        WHERE d.decision_id = NEW.decision_id AND d.kind = 'approval_answer' AND d.choice = 'reject'
          AND d.agent_id = NEW.agent_id AND d.conversation_id = NEW.conversation_id
    ) THEN
        RAISE EXCEPTION 'card feedback needs its declined approval' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER check_decline BEFORE INSERT OR UPDATE OF decision_id, agent_id, conversation_id, about
    ON memory.corrections FOR EACH ROW EXECUTE FUNCTION memory.check_decline();

ALTER TABLE memory.standing_rules
    ADD COLUMN reason text NOT NULL DEFAULT '',
    ADD COLUMN "check" text NOT NULL DEFAULT 'prompt' CHECK ("check" IN ('prompt','judge','auto')),
    ADD COLUMN correction_id uuid REFERENCES memory.corrections(correction_id),
    ADD COLUMN outcome text NOT NULL DEFAULT 'pending' CHECK (outcome IN ('pending','helped','no_effect','harmful','encoded')),
    ADD COLUMN evidence text NOT NULL DEFAULT '',
    ADD COLUMN ineffective integer NOT NULL DEFAULT 0,
    ADD CONSTRAINT outcome_evidence CHECK (outcome = 'pending' OR btrim(evidence) <> '');

-- Keep the existing version writer as the only way to create or revise a rule.
CREATE FUNCTION memory.rule_reason(p_id uuid, p_version integer, p_reason text, p_from uuid)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller text := public.lina_current_agent();
    why text := p_reason;
BEGIN
    IF p_from IS NOT NULL THEN
        SELECT reason INTO STRICT why FROM memory.corrections
            WHERE correction_id = p_from AND agent_id = caller AND about = 'card' FOR UPDATE;
    END IF;
    UPDATE memory.standing_rules SET reason = why, correction_id = p_from
        WHERE rule_id = p_id AND version = p_version AND recorded_by = 'agent:' || caller AND status = 'active';
    IF NOT FOUND THEN RAISE EXCEPTION 'missing rule version'; END IF;
END $$;
REVOKE ALL ON FUNCTION memory.rule_reason FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.rule_reason TO lina_app;

CREATE FUNCTION memory.copy_card_reason() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE memory.standing_rules SET reason = NEW.reason
        WHERE correction_id = NEW.correction_id AND status = 'active';
    RETURN NEW;
END $$;
CREATE TRIGGER copy_card_reason AFTER UPDATE OF reason ON memory.corrections
    FOR EACH ROW WHEN (NEW.about = 'card') EXECUTE FUNCTION memory.copy_card_reason();

-- The checker receives the offer on the third consecutive miss only. A later success resets the count.
CREATE FUNCTION memory.rule_outcome(p_id uuid, p_version integer, p_result text, p_evidence text)
RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    offer text;
BEGIN
    UPDATE memory.standing_rules SET outcome = p_result, evidence = p_evidence,
        ineffective = CASE WHEN p_result = 'no_effect' THEN ineffective + 1 ELSE 0 END
        WHERE rule_id = p_id AND version = p_version AND status = 'active'
          AND agent_id IN ('*', 'agent:' || public.lina_current_agent())
        RETURNING CASE WHEN ineffective = 3 THEN
            'This made no difference in three checks. Retire “' || regexp_replace(statement, '\s+', ' ', 'g') || '”?' END INTO offer;
    RETURN offer;
END $$;
REVOKE ALL ON FUNCTION memory.rule_outcome FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.rule_outcome TO lina_app;

CREATE FUNCTION memory.clear_rule_feedback() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.reason := '';
    NEW.correction_id := NULL;
    NEW.outcome := 'pending';
    NEW.evidence := '';
    NEW.ineffective := 0;
    RETURN NEW;
END $$;
CREATE TRIGGER clear_rule_feedback BEFORE UPDATE OF forgotten_at ON memory.standing_rules
    FOR EACH ROW WHEN (NEW.forgotten_at IS NOT NULL) EXECUTE FUNCTION memory.clear_rule_feedback();
