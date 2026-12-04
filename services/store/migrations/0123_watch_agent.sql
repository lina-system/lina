-- The agent that watches all goals (lina#1697): a setting of the person's of its own. Null leaves the job with
-- lina_agent, as before.
ALTER TABLE work.person ADD COLUMN watch_agent text CHECK (watch_agent IS NULL OR length(watch_agent) > 0);
