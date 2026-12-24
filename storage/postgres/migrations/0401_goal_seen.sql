-- Up to when the person has seen the news of an ended goal (lina#384), and the failed runs they saw in it: its end, or
-- a run that failed after it. A failure carries the time its transaction began, so the time alone can miss a late one.
-- NULL, before the newest news, or a failed run that is not listed: not opened since.
-- Rollback: ALTER TABLE goals.goals DROP COLUMN seen_at, DROP COLUMN seen_runs;

ALTER TABLE goals.goals ADD COLUMN seen_at timestamptz, ADD COLUMN seen_runs uuid[] NOT NULL DEFAULT '{}';

-- What ended before these columns counts as seen, so an upgrade does not put old work before the person.
UPDATE goals.goals g SET (seen_at, seen_runs) = (
    SELECT greatest(g.state_at, max(r.state_at)),
        coalesce(array_agg(r.run_id) FILTER (WHERE r.state IN ('rejected', 'unverified', 'cancelled')), '{}')
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = g.goal_id)
WHERE g.state IN ('done', 'stopped');
