-- Whether the person's answer came from an owner device (lina#21). Only such an answer lets an agent resume a stopped
-- goal. An answer stored before this migration names no device, so it resumes nothing.
-- Rollback: ALTER TABLE goals.todos DROP COLUMN owner_device;
ALTER TABLE goals.todos ADD COLUMN owner_device boolean NOT NULL DEFAULT false;
