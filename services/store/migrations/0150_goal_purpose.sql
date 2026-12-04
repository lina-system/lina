-- A goal keeps why the person wants it, in their terms, apart from direction, the working
-- direction of its session (lina#1792). A goal opened before this column has no purpose.
ALTER TABLE work.goals ADD COLUMN purpose text CHECK (purpose <> '');
