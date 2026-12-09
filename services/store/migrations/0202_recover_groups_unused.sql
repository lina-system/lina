-- Nothing writes the process group of a call any more: the core's own terminal tool, the one writer (0067), went
-- with the core's turn loop, and so did the read a starting core made of the groups. The function goes. The two
-- columns stay, because a migration drops no column (scripts/ci/check_migration_data.py), and say so.
-- Rollback: CREATE the function as 0067_core_recover_groups.sql does, with its REVOKE and GRANT, and
-- COMMENT ON COLUMN ... IS NULL for both columns.
DROP FUNCTION IF EXISTS memory.staged_groups();
COMMENT ON COLUMN memory.tool_calls.process_group IS
    'Unused: written by no release since the core''s terminal tool was deleted. Kept because a migration drops no column.';
COMMENT ON COLUMN memory.tool_calls.group_started IS
    'Unused: written by no release since the core''s terminal tool was deleted. Kept because a migration drops no column.';
