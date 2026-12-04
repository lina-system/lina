-- A task keeps what it is for, in the person's words, apart from done_when, the check a run is
-- verified by (lina#1699). A task planned before this column has no purpose.
ALTER TABLE work.tasks ADD COLUMN purpose text CHECK (purpose <> '');
