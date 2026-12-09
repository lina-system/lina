-- What an approval's to-do asks the person's yes for (lina#278). A call that needs the person's yes on the engine
-- becomes a to-do (crate::ask::todo), and its card shows what is approved: approval holds the call's target, masked as
-- the summary is, the code of the rule that asked when it has one, and for a secret's delete or share the named values
-- the app lays out (the item's title, the vault's name, a share's addresses and times). It never holds a field's label
-- or a value. Null on every other to-do, and on an approval's to-do opened before this column.
-- Rollback: ALTER TABLE work.todos DROP COLUMN approval;

ALTER TABLE work.todos ADD COLUMN approval jsonb;
