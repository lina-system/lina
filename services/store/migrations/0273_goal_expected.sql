-- NULL until the goal session sets it with plan, and for a part handed to another agent.
ALTER TABLE goals.goals ADD COLUMN expected text CHECK (expected <> '');
-- A line a goal leaves stays as its own row, so a corrected line does not erase the earlier one (lina#1080).
CREATE TABLE goals.goal_expected (
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    n int NOT NULL CHECK (n > 0),
    expected text NOT NULL CHECK (expected <> ''),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (goal_id, n)
);
GRANT SELECT, INSERT ON goals.goal_expected TO lina_app;
