-- A claim that has not yet appeared in a node report still occupies capacity.
ALTER TABLE goals.runs ADD COLUMN reservation jsonb;
