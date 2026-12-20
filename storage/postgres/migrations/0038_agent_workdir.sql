-- The agent's working directory, where the tools of the Rust core resolve a relative path (lina#1089). The core's own
-- directory is never that base, so an agent with none (NULL) has no relative paths at all. The CHECK is the one guard
-- against a relative directory.
ALTER TABLE memory.agents
    ADD COLUMN workdir text CHECK (workdir LIKE '/%');
