-- Whether the person's answer came from an owner device (lina#21). An answer stored before this migration names none.
-- Rollback: ALTER TABLE goals.todos DROP COLUMN owner_device;
ALTER TABLE goals.todos ADD COLUMN owner_device boolean NOT NULL DEFAULT false;
