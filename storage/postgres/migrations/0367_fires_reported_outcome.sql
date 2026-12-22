-- Built-in read-only routine checks can finish a scheduled time with a fixed core-worded report
-- and no model turn (lina#1772). Existing rows are untouched.
-- Rollback: remove fires rows where dispatch = 'reported' or outcome = 'reported', then restore
-- fire_outcome and fire_dispatch from 0300_routine_checks.sql.

ALTER TABLE public.fires
    DROP CONSTRAINT fire_outcome,
    DROP CONSTRAINT fire_dispatch,
    ADD CONSTRAINT fire_outcome CHECK (
        CASE WHEN outcome IS NULL THEN reason IS NULL
             WHEN outcome IN ('quiet', 'skipped_by_check', 'reported') THEN reason IS NULL
             WHEN outcome = 'failed' THEN reason IS NOT NULL AND btrim(reason) <> ''
             ELSE false END),
    ADD CONSTRAINT fire_dispatch CHECK (
        (check_id IS NULL) = (check_deadline IS NULL) AND
        (dispatch IS NULL) = (routine_revision IS NULL) AND
        (outcome IS NOT DISTINCT FROM 'skipped_by_check') = (dispatch IS NOT DISTINCT FROM 'skipped') AND
        (outcome IS NOT DISTINCT FROM 'reported') = (dispatch IS NOT DISTINCT FROM 'reported') AND
        CASE WHEN dispatch IS NULL THEN turn_id IS NOT NULL AND check_id IS NULL
             WHEN dispatch IN ('checking', 'cancelled', 'skipped') THEN
                 turn_id IS NULL AND check_id IS NOT NULL AND NOT quiet AND (dispatch = 'skipped' OR outcome IS NULL)
             WHEN dispatch = 'reported' THEN
                 turn_id IS NULL AND check_id IS NULL AND NOT quiet
             WHEN dispatch IN ('queued', 'started', 'ended') THEN turn_id IS NOT NULL
             ELSE false END);
