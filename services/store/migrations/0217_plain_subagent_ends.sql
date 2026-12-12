-- The plain subagent run is gone (lina#582): no code claims a run whose tool is `subagent`, and `plan` refuses the
-- tool. What the record holds of it is ended here, so that no goal waits on work nothing will do:
--   * a queued or running run of that tool ends as a run the core lost (`rejected`, cause `lost`, verified by the
--     core), which is what the lost-run rule gave a plain run whose lease ran out;
--   * a planned task of that tool is dropped with a reason, so the goal session plans the look-up again as a call of
--     the task tool in its own session, or as a run on a machine. A task left planned would be started again with the
--     same tool by the driver, or by a retry, and wait in the queue for ever.
-- Runs that ended before keep their state, and so do the tasks they proved. Each run and task changed gets the event
-- the core appends for it, and each goal touched reads as changed, so it is woken once nothing else is pending.
-- Rollback: none. The ended runs and dropped tasks were of a tool the core no longer starts.

SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0));

WITH ended AS (
    UPDATE goals.runs r
    SET state = 'rejected', cause = 'lost', verified_by = 'core', claim = NULL, lease_until = NULL, state_at = now()
    FROM goals.tasks t
    WHERE t.task_id = r.task_id AND r.state IN ('queued', 'running') AND coalesce(r.tool, t.tool) = 'subagent'
    RETURNING r.run_id, t.goal_id
), gone AS (
    UPDATE goals.tasks
    SET state = 'dropped', state_at = now(),
        state_why = 'the tool subagent no longer exists: plan the look-up again as a call of the task tool in the goal session, or as a run on a machine'
    WHERE state = 'planned' AND tool = 'subagent'
    RETURNING task_id, goal_id
), told AS (
    INSERT INTO public.events (source, kind, id)
    SELECT 'goals', 'run', run_id::text FROM ended
    UNION ALL
    SELECT 'goals', 'task', task_id::text FROM gone
)
UPDATE goals.goals
SET changed_at = now(), wake_tries = 0
WHERE goal_id IN (SELECT goal_id FROM ended UNION SELECT goal_id FROM gone);
