-- Rollback before the first answer: restore the constraint and view from 0281, then remove the two grant columns.
ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (
        kind IN ('kept', 'undone', 'removed', 'refused', 'act', 'routine', 'withdrawn', 'approval_answer')
    );

-- A past answer is evidence of that response only. It cannot justify a later decision.
CREATE OR REPLACE VIEW permissions.standing_decisions WITH (security_invoker = true) AS
SELECT d.decision_id, d.agent_id, d.conversation_id, d.kind, d.what, d.choice, d.evidence, d.undo, d.at, d.spent_by
FROM permissions.decisions AS d
WHERE d.kind NOT IN ('withdrawn', 'approval_answer')
    AND NOT EXISTS (
        SELECT FROM permissions.decisions AS w
        WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
    );

-- Existing grants have no recorded answer. Never assign them a later card's identity.
ALTER TABLE permissions.call_grants
    ADD COLUMN answer_id bigint REFERENCES permissions.decisions (decision_id),
    ADD COLUMN revoked_at timestamptz;
