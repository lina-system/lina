-- The forge repository that holds a run's file at `commit` (lina#1408). A goal's files move from the inbox repository
-- to its area's when the goal gets an area, so the goal's area does not say where a committed file is.
ALTER TABLE work.artifacts ADD COLUMN repo text;
UPDATE work.artifacts a SET repo = coalesce(g.area, 'inbox')
    FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
    WHERE a.run_id = r.run_id AND a.commit IS NOT NULL;
ALTER TABLE work.artifacts ADD CONSTRAINT artifacts_repo_with_commit CHECK ((repo IS NULL) = (commit IS NULL));

-- Since when the folder of a goal that got an area is leaving the inbox repository; null once it left, and for a goal
-- that never had one there.
ALTER TABLE work.goals ADD COLUMN leaving_inbox_since timestamptz;
