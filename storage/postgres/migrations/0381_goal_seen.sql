-- Up to when the person has seen the news of an ended goal (lina#384): its end, or a run that failed after it.
-- NULL, or before the newest news: not opened since.
-- Rollback: ALTER TABLE goals.goals DROP COLUMN seen_at;

ALTER TABLE goals.goals ADD COLUMN seen_at timestamptz;

-- What ended before this column counts as seen, so an upgrade does not put old work before the person.
UPDATE goals.goals g SET seen_at = greatest(g.state_at, (
    SELECT max(r.state_at) FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = g.goal_id))
WHERE g.state IN ('done', 'stopped');
