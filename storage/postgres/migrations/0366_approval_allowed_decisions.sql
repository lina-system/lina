-- Record what fact or rule allowed an ordinary action in permissions.decisions (lina#2213, #586, #607).
-- An `allowed` row is audit evidence for that call alone, never a standing ground for a later judgment.
-- Rollback before the first allowed row: restore the constraint and view from 0302.
ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (
        kind IN ('kept', 'undone', 'removed', 'refused', 'act', 'routine', 'withdrawn', 'approval_answer', 'allowed')
    );

CREATE OR REPLACE VIEW permissions.standing_decisions WITH (security_invoker = true) AS
SELECT d.decision_id, d.agent_id, d.conversation_id, d.kind, d.what, d.choice, d.evidence, d.undo, d.at, d.spent_by
FROM permissions.decisions AS d
WHERE d.kind NOT IN ('withdrawn', 'approval_answer', 'allowed')
    AND NOT EXISTS (
        SELECT FROM permissions.decisions AS w
        WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
    );
