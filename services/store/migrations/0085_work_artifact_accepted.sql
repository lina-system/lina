-- When the person accepted a run's file (lina#1519), on the Desk or by marking its goal done. Until then the file is a
-- draft, whatever its run's state: the core's verdict says the run did its task, not that the person takes the file.
ALTER TABLE work.artifacts ADD COLUMN accepted_at timestamptz;
