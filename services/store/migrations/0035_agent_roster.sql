-- The name the person knows an agent by and the agent's field, for the system prompt the Rust core writes when it
-- starts a conversation (lina#1114). Live rows exist, so both default to empty: an agent with no display name goes
-- by its id, and one with no field states none.
ALTER TABLE memory.agents
    ADD COLUMN display_name text NOT NULL DEFAULT '',
    ADD COLUMN specialty text NOT NULL DEFAULT '';
