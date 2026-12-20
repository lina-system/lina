-- A decision on the person's ground carries what it rests on (lina#1836): plan records one sentence in why for a
-- tier-3 decision, and a goal's end gives it to that decision's to-do as its reason. Rows before this hold none.
-- Rollback: drop the column.
ALTER TABLE work.decisions ADD COLUMN why text;
