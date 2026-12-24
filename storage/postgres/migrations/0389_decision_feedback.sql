-- The person's correction of a done goal's result, kept as feedback on each decision its finish report lists
-- (lina#1684). One row for each message and decision: `message_uid` is the `talk.messages.uid` of the message that opened
-- the follow-up goal, and `goal_id` with `finished_at` (the goal's `state_at` then) names the finish the person reviewed,
-- since a done mark that was undone can be set again. A row holds no words of the person. The app adds rows and never
-- changes one; forgetting or deleting the message removes its rows in the same transaction.
-- Rollback: DROP TRIGGER feedback_withdraw_on_message_forget ON talk.messages;
--     DROP TRIGGER feedback_withdraw_on_message_delete ON talk.messages;
--     DROP FUNCTION talk.feedback_on_message_gone(), goals.withdraw_decision_feedback(text);
--     DROP TABLE goals.decision_feedback;

CREATE TABLE goals.decision_feedback (
    message_uid text NOT NULL,
    decision_id bigint NOT NULL REFERENCES goals.decisions (decision_id),
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    finished_at timestamptz NOT NULL,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (message_uid, decision_id)
);

-- As goals.decisions (0347): shared between agents, and seen and written only in the owner's conversations.
ALTER TABLE goals.decision_feedback ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.decision_feedback FORCE ROW LEVEL SECURITY;
CREATE POLICY lina_work_all ON goals.decision_feedback USING (true) WITH CHECK (true);
CREATE POLICY lina_owner_holder_select ON goals.decision_feedback AS RESTRICTIVE FOR SELECT
    USING ('owner' = ANY (public.lina_current_holders()));
CREATE POLICY lina_owner_holder_insert ON goals.decision_feedback AS RESTRICTIVE FOR INSERT
    WITH CHECK (public.lina_current_person() = 'owner');

REVOKE ALL ON goals.decision_feedback FROM lina_app;
GRANT SELECT, INSERT ON goals.decision_feedback TO lina_app;

CREATE FUNCTION goals.withdraw_decision_feedback(p_message_uid text) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM goals.decision_feedback WHERE message_uid = p_message_uid;
$$;
REVOKE ALL ON FUNCTION goals.withdraw_decision_feedback(text) FROM PUBLIC, lina_app;

CREATE FUNCTION talk.feedback_on_message_gone() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM goals.withdraw_decision_feedback(OLD.uid);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.feedback_on_message_gone() FROM PUBLIC, lina_app;
CREATE TRIGGER feedback_withdraw_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.feedback_on_message_gone();
CREATE TRIGGER feedback_withdraw_on_message_delete
    AFTER DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION talk.feedback_on_message_gone();
