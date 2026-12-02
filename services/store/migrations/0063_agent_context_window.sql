-- The agent's model's context window in tokens (lina#1315). The core lets the references of one message hold at most
-- half of it (lina#1072).
ALTER TABLE memory.agents
    ADD COLUMN context_window integer NOT NULL DEFAULT 200000;
