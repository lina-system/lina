-- The vault items a task's run needs (lina#1671, docs/design/secrets.md "A run"): each entry names an item by its
-- title, a field by its label, and the variable the tool reads it from, with `file` when the program wants a key file.
-- Names only, never a value: the claim reads the values and hands them to the run, and the titles are checked again
-- there, since the vault may have changed since the plan.
ALTER TABLE work.tasks ADD COLUMN secrets jsonb NOT NULL DEFAULT '[]';
