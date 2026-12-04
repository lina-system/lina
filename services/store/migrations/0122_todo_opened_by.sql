-- Who opened a to-do is its own mark, so no rule reads the recommendation to tell the agent's from the person's
-- (lina#1690). A person's to-do from POST /work/items has no once_key and no why; todo_open always wrote a why, and the
-- core's own (a goal's ask, a lapsed question) carries a once_key.
ALTER TABLE work.todos ADD COLUMN opened_by text NOT NULL DEFAULT 'person' CHECK (opened_by IN ('person', 'agent'));
UPDATE work.todos SET opened_by = 'agent' WHERE once_key IS NOT NULL OR why <> '';
ALTER TABLE work.todos ALTER COLUMN opened_by DROP DEFAULT;
