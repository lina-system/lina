-- The core's copy of the checker skill at worker start, separate from worker uploads.
ALTER TABLE goals.runs ADD COLUMN kit_checker jsonb;
