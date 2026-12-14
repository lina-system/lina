-- The closed goal a goal follows (lina#54): a goal that did not turn out right is never opened again; the person says
-- it again and a new goal is opened that names the old one here. NULL on a goal that follows none, as on every row
-- from before this column. Several goals may follow one.
-- Rollback: ALTER TABLE goals.goals DROP COLUMN follows;

ALTER TABLE goals.goals ADD COLUMN follows uuid REFERENCES goals.goals (goal_id) CHECK (follows <> goal_id);
CREATE INDEX goals_follows ON goals.goals (follows) WHERE follows IS NOT NULL;
