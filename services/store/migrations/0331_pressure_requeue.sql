-- Retain the same attempt and the last confirmed input revision across displacement.
ALTER TABLE goals.runs
    ADD COLUMN requeue_reason text CHECK (requeue_reason IN ('pressure', 'drain')),
    ADD COLUMN requeue_count integer NOT NULL DEFAULT 0,
    ADD COLUMN requeue_from uuid,
    ADD COLUMN delivered_rules jsonb;

-- A displaced assignment's staged names must not be visible to the next verifier.
-- Keep committed outputs and the independently digested resume points.
CREATE FUNCTION goals.detach_staged_outputs() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    DELETE FROM goals.artifacts WHERE run_id = OLD.run_id AND commit IS NULL;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION goals.detach_staged_outputs() FROM PUBLIC;
CREATE TRIGGER detach_staged_outputs AFTER UPDATE OF requeue_count ON goals.runs
    FOR EACH ROW WHEN (NEW.requeue_count > OLD.requeue_count)
    EXECUTE FUNCTION goals.detach_staged_outputs();
