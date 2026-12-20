-- The conversation a to-do outside goals was asked in (lina#766): `todo_open` gives the person's earlier answer to the
-- same decision only in that conversation. NULL when that is not known: a row from before this column, a to-do the
-- person opened, or one asked again from another conversation. A NULL row is never answered from the record.
-- Rollback: ALTER TABLE goals.todos DROP COLUMN asked_in;

ALTER TABLE goals.todos ADD COLUMN asked_in uuid REFERENCES talk.conversations (conversation_id) ON DELETE SET NULL;
