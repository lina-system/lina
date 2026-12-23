-- When the person last opened a goal after it ended (lina#384). NULL, or before state_at: not opened since it ended.
-- Rollback: ALTER TABLE goals.goals DROP COLUMN seen_at;

ALTER TABLE goals.goals ADD COLUMN seen_at timestamptz;

-- A goal that ended before this column counts as seen, so an upgrade does not put old work before the person.
UPDATE goals.goals SET seen_at = state_at WHERE state IN ('done', 'stopped');
