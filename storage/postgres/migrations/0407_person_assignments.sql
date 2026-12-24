-- The lead, the agent that keeps the person's to-dos and the person's time zone are saved apart, so a new lead moves
-- neither of the others (lina#1634). A store that never changed its lead reads as before: every column stays null.
-- Rollback: ALTER TABLE world.person DROP COLUMN todo_agent, DROP COLUMN first_lead, DROP COLUMN timezone;

ALTER TABLE world.person
    -- The agent the person chose for their to-dos.
    ADD COLUMN todo_agent text CHECK (todo_agent IS NULL OR length(todo_agent) > 0),
    -- The lead before the first change. What the person never chose an agent for stays with it.
    ADD COLUMN first_lead text CHECK (first_lead IS NULL OR length(first_lead) > 0),
    -- The person's own time zone. Null: their lead's zone, which the first change of lead saves here.
    ADD COLUMN timezone text CHECK (timezone IS NULL OR length(timezone) > 0);
