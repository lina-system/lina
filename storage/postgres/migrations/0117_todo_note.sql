-- A to-do closed from the chat keeps the person's words as its answer and the agent's line as its note
-- (lina#1662). Rows already closed keep no note.
ALTER TABLE work.todos ADD COLUMN note text;
