CREATE TABLE public.mail_report_questions (
    turn_id uuid PRIMARY KEY REFERENCES talk.turns ON DELETE CASCADE,
    binding_id bigint NOT NULL REFERENCES memory.routine_bindings ON DELETE CASCADE,
    notice_id uuid NOT NULL REFERENCES talk.notices ON DELETE CASCADE,
    held_at timestamptz NOT NULL,
    code text NOT NULL,
    settings_rev integer NOT NULL
);
REVOKE ALL ON public.mail_report_questions FROM PUBLIC, lina_app;

CREATE FUNCTION talk.settle_mail_report() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    q public.mail_report_questions;
    args text;
BEGIN
    DELETE FROM public.mail_report_questions WHERE turn_id=NEW.turn_id RETURNING * INTO q;
    IF NOT FOUND OR NEW.state <> 'complete' THEN RETURN NULL; END IF;
    IF (SELECT count(*) FROM talk.tool_calls WHERE turn_id=NEW.turn_id) <> 1 THEN RETURN NULL; END IF;
    SELECT call->'function'->>'arguments' INTO args FROM talk.messages m
        CROSS JOIN LATERAL jsonb_array_elements(m.tool_calls) AS call
        JOIN talk.tool_calls c ON c.turn_id=NEW.turn_id AND c.call_id=call->>'id'
        WHERE m.turn_id=NEW.turn_id AND m.role='assistant' AND m.forgotten_at IS NULL
        AND c.state='done' AND c.tool_name='routine_report_failure';
    BEGIN
        IF args::jsonb IS DISTINCT FROM jsonb_build_object('source','mail_count','reason',q.code) THEN RETURN NULL; END IF;
    EXCEPTION WHEN data_exception THEN
        RETURN NULL;
    END;
    UPDATE public.fires f SET quiet=true
        FROM public.routines r JOIN memory.routine_bindings b USING(routine_id)
        JOIN public.mail_period_declarations d ON d.binding_id=b.id
        JOIN memory.channel_passes p ON p.node='core' AND p.channel='mail'
        JOIN talk.notices n ON n.notice_id=q.notice_id AND n.at>=p.held_at AND n.kind='channel_failing'
        WHERE f.turn_id=NEW.turn_id AND f.routine_id=r.routine_id AND f.outcome='failed' AND f.reason=q.code
        AND r.keeper=NEW.agent_id AND r.conversation_id=NEW.conversation_id AND r.state='on'
        AND b.id=q.binding_id AND b.revision=r.routine_revision AND d.released_at IS NULL
        AND p.held_at=q.held_at AND p.failed_code=q.code AND p.told AND n.data->>'code'=q.code
        AND q.settings_rev=(SELECT max(rev) FROM public.settings);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.settle_mail_report() FROM PUBLIC;
-- Run after routine_settle so a hidden failure remains failed.
CREATE TRIGGER settle_mail_report AFTER UPDATE OF state ON talk.turns FOR EACH ROW
    WHEN (OLD.state IN ('queued','running') AND NEW.state NOT IN ('queued','running'))
    EXECUTE FUNCTION talk.settle_mail_report();
