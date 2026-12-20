-- A terminal command records the process group it starts and that group's leader start time (lina#1434). Recovery
-- reads them before memory.recover_turns marks the call unknown, and ends the group when the leader is still that
-- process. Both columns are set together: a group with no start time could not be told from a reused process id.
ALTER TABLE memory.tool_calls
    ADD COLUMN process_group integer,
    ADD COLUMN group_started text,
    ADD CONSTRAINT tool_calls_group CHECK ((process_group IS NULL) = (group_started IS NULL));

-- The connection that holds the core lock has no agent set, so row-level security would show it nothing. This runs
-- with the rights of the role that ran migrate, as memory.recover_turns does.
CREATE FUNCTION memory.staged_groups()
    RETURNS TABLE (process_group integer, group_started text)
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT process_group, group_started FROM memory.tool_calls
    WHERE state = 'staged' AND process_group IS NOT NULL AND group_started IS NOT NULL $$;
REVOKE ALL ON FUNCTION memory.staged_groups() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.staged_groups() TO lina_app;
