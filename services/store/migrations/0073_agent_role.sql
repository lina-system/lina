-- The agent's role in LINA's work-instruction skills (lina#567). The skills index and the skill tools offer an agent
-- only the skills its role may start, so the role is read from this row and never from a request. An agent with no
-- role starts only the skills open to every role.
ALTER TABLE memory.agents
    ADD COLUMN role text NOT NULL DEFAULT '';
