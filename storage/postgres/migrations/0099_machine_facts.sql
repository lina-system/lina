-- A machine says what it has in every poll (lina#1597). The facts hold its slots, so room goes: it was written at the
-- join only and could part from the runner's own count. A machine reads as no slots until its next poll.
ALTER TABLE work.machines ADD COLUMN facts jsonb NOT NULL DEFAULT '{}';
ALTER TABLE work.machines DROP COLUMN room;
