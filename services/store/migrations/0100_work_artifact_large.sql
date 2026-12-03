-- A large file of a run (lina#1588): the bytes are an object of the large-file store under their sha256, never staged
-- on the core; the commit pass writes a pointer in their place.
ALTER TABLE work.artifacts ADD COLUMN large boolean NOT NULL DEFAULT false;
