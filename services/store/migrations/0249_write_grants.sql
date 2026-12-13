-- A write outside a task's folder that the person allowed on its card (lina#403): one target on one node, for the
-- next run of one task. The core opens the row with the card (todo_id). When the card ends, ended_at is set, and
-- granted_at too only when the person's own approve ended it while the task was still planned; a reopen before a run
-- took the write clears both. The first run of the task claimed after the grant takes the row (run_id, taken_at) on
-- whichever node it lands, so no later run, and no run queued again after a lost one, gets the write. A run claimed
-- on another node gets no write. Nothing here reads the card's answer text after it ended. No row is deleted.
-- Rollback: DROP TABLE permissions.write_grants;

CREATE TABLE permissions.write_grants (
    todo_id uuid PRIMARY KEY REFERENCES goals.todos (todo_id),
    agent_id text NOT NULL,
    task_id uuid NOT NULL REFERENCES goals.tasks (task_id),
    node_id uuid NOT NULL REFERENCES public.nodes (node_id),
    -- An absolute path on the node, as the card showed it.
    target text NOT NULL CHECK (left(target, 1) = '/' AND target <> '/'),
    ended_at timestamptz,
    granted_at timestamptz,
    run_id uuid REFERENCES goals.runs (run_id),
    taken_at timestamptz,
    CHECK (granted_at IS NULL OR ended_at IS NOT NULL),
    CHECK (run_id IS NULL OR granted_at IS NOT NULL),
    CHECK ((run_id IS NULL) = (taken_at IS NULL))
);
-- A task has one write pending at a time: a card unanswered, or granted and not taken yet.
CREATE UNIQUE INDEX write_grants_one_pending ON permissions.write_grants (task_id)
    WHERE run_id IS NULL AND (ended_at IS NULL OR granted_at IS NOT NULL);

CREATE POLICY lina_core_rows ON permissions.write_grants
    USING (public.lina_current_agent() IS NULL)
    WITH CHECK (public.lina_current_agent() IS NULL);

GRANT SELECT, INSERT, UPDATE ON permissions.write_grants TO lina_app;
