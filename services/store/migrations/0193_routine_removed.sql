-- A routine can be removed from the app (lina#1900). Its fires reference it, so a removed routine stays as a row with
-- state `removed` and keeps them; every read and the tick skip it. The name of a removed routine is free again: the
-- unique (keeper, name) becomes a partial unique index over the routines that are not removed.
-- Rollback: DELETE FROM work.fires WHERE routine_id IN (SELECT routine_id FROM work.routines WHERE state = 'removed');
-- DELETE FROM work.routines WHERE state = 'removed'; DROP INDEX work.routines_name_live; ALTER TABLE work.routines
-- DROP CONSTRAINT routines_state_check, ADD CONSTRAINT routines_state_check CHECK (state IN ('on', 'off')), ADD
-- CONSTRAINT routines_keeper_name_key UNIQUE (keeper, name).

ALTER TABLE work.routines
    DROP CONSTRAINT routines_state_check,
    ADD CONSTRAINT routines_state_check CHECK (state IN ('on', 'off', 'removed')),
    DROP CONSTRAINT routines_keeper_name_key;

CREATE UNIQUE INDEX routines_name_live ON work.routines (keeper, name) WHERE state <> 'removed';
