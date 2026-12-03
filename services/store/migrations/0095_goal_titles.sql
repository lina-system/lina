-- A title a goal leaves stays as its own row, so a later title does not erase the earlier one (lina#1558).
CREATE TABLE work.goal_titles (
    goal_id uuid NOT NULL REFERENCES work.goals (goal_id),
    n int NOT NULL CHECK (n > 0),
    title text NOT NULL CHECK (title <> ''),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (goal_id, n)
);
GRANT SELECT, INSERT ON work.goal_titles TO lina_app;
