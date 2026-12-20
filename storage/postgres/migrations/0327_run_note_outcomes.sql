ALTER TABLE goals.run_notes ADD COLUMN outcome text
    CHECK (outcome IN ('taken', 'queued', 'not_known', 'refused'));

UPDATE goals.run_notes n SET outcome = CASE WHEN handed_at IS NULL THEN 'refused' ELSE 'not_known' END
FROM goals.runs r WHERE r.run_id = n.run_id AND r.state <> 'running';

CREATE INDEX run_notes_run ON goals.run_notes (run_id, at);

-- Claim loss, cancellation and normal completion all close the same delivery window.
-- The run row also serializes node activity, so no writer can take these sequence numbers.
CREATE FUNCTION goals.close_run_notes() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    WITH closed AS (
        UPDATE goals.run_notes SET outcome = CASE WHEN handed_at IS NULL THEN 'refused' ELSE 'not_known' END
        WHERE run_id = OLD.run_id AND outcome IS NULL
        RETURNING note_id, at, outcome
    )
    INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
    SELECT OLD.run_id, (SELECT coalesce(max(seq), 0) FROM goals.run_activity WHERE run_id = OLD.run_id)
        + row_number() OVER (ORDER BY at, note_id), 'text',
        jsonb_build_object('message', 'run_note:' || note_id, 'text', outcome), clock_timestamp()
    FROM closed;
    RETURN NEW;
END;
$$;

CREATE TRIGGER close_run_notes AFTER UPDATE OF state, claim ON goals.runs
    FOR EACH ROW WHEN (OLD.state = 'running' AND (NEW.state <> 'running' OR NEW.claim IS DISTINCT FROM OLD.claim))
    EXECUTE FUNCTION goals.close_run_notes();
