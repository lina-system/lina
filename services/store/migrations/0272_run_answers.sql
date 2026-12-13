-- The person's answers on a task and the runs of that task they reached (lina#1058). A row holds the version of one
-- answer (the to-do's state_at when the person answered it) that reached one run. `via = 'brief'`: it was written into
-- the brief the run was queued with. `via = 'note'`: a poll handed it to the running run. `reached_at` is when the
-- run's node got it (the claim for a brief, the poll for a note) and `read_at` when the run took it in (the claim for
-- a brief, the node's end report for a note). An answer the person gave after the run's brief was written whose
-- version no row of the run has read is unread, and the core accepts no run that ends with one.
-- Rollback: DROP TABLE goals.run_answers;

CREATE TABLE goals.run_answers (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    todo_id uuid NOT NULL REFERENCES goals.todos (todo_id),
    answered_at timestamptz NOT NULL,
    via text NOT NULL CHECK (via IN ('brief', 'note')),
    reached_at timestamptz,
    read_at timestamptz,
    PRIMARY KEY (run_id, todo_id),
    CHECK (read_at IS NULL OR reached_at IS NOT NULL),
    CHECK (via = 'brief' OR reached_at IS NOT NULL)
);
GRANT SELECT, INSERT, UPDATE ON goals.run_answers TO lina_app;

-- A run that is live at the upgrade keeps what it had before: every answer of its task counts as in its brief.
INSERT INTO goals.run_answers (run_id, todo_id, answered_at, via, reached_at, read_at)
SELECT r.run_id, w.todo_id, w.state_at, 'brief',
    CASE WHEN r.state <> 'queued' THEN r.state_at END,
    CASE WHEN r.state <> 'queued' THEN r.state_at END
FROM goals.runs r JOIN goals.todos w ON w.task_id = r.task_id
WHERE r.state IN ('queued', 'running', 'checking', 'unverified')
    AND w.state = 'done' AND w.ended_by = 'person' AND w.answer IS NOT NULL AND w.answer <> ''
    AND w.approval IS NULL AND NOT coalesce(w.once_key LIKE 'question:%:approval:%', false);
