-- The forge commit that holds a run's file (lina#1472). Null while the file is only staged in the core's data folder;
-- once set, the forge copy at that commit is the original and the staged copy may be gone.
ALTER TABLE work.artifacts ADD COLUMN commit text;
