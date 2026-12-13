-- A task keeps its handoff contract apart from its brief (lina#167): the proof its result must bring, which the goal
-- session's `verify` reads before it accepts a run, and the outward steps the task allows. A task planned before
-- these columns names no proof and allows no outward step, and its runs are accepted as before.
ALTER TABLE goals.tasks
    ADD COLUMN proof jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(proof) = 'array'),
    ADD COLUMN outward jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(outward) = 'array');
