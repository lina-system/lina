-- Each call's verdict is a decision row that names its rule, its turn and its call (lina#586). `blocked` is a call
-- that did not run, and `guarded` a call the rules let through that a guard below them refused before its first step:
-- its evidence holds the guard's id and the `allowed` decision. Both speak for that call alone and are never a standing
-- ground. A row written before this migration names no turn, so no call reads it as its verdict.
-- Rollback before the first blocked or guarded row: drop the two indexes and restore the constraint and view from 0366.
ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (
        kind IN ('kept', 'undone', 'removed', 'refused', 'act', 'routine', 'withdrawn', 'approval_answer', 'allowed',
            'blocked', 'guarded')
    );

-- Under row-level security only a leakproof condition searches an index, which one on the JSON is not. So a chat's
-- verdicts are found by the column.
CREATE INDEX decisions_call ON permissions.decisions (conversation_id) WHERE evidence ? 'call';
CREATE INDEX decisions_guarded ON permissions.decisions ((evidence -> 'allowed')) WHERE kind = 'guarded';

CREATE OR REPLACE VIEW permissions.standing_decisions WITH (security_invoker = true) AS
SELECT d.decision_id, d.agent_id, d.conversation_id, d.kind, d.what, d.choice, d.evidence, d.undo, d.at, d.spent_by
FROM permissions.decisions AS d
WHERE d.kind NOT IN ('withdrawn', 'approval_answer', 'allowed', 'blocked', 'guarded')
    AND NOT EXISTS (
        SELECT FROM permissions.decisions AS w
        WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
    );
