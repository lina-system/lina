-- Rollback: DROP TABLE permissions.mcp_installs;
-- An approved connection that is not saved yet. The approval opens the row; the registration or its refusal closes it.
-- Earlier approvals get no row: whether they were saved must not be inferred.
CREATE TABLE permissions.mcp_installs (
    approval_id uuid PRIMARY KEY,
    answer_id bigint NOT NULL UNIQUE,
    client text NOT NULL,
    pending boolean NOT NULL DEFAULT true
);
ALTER TABLE permissions.mcp_installs ENABLE ROW LEVEL SECURITY;
CREATE POLICY pending_list ON permissions.mcp_installs FOR SELECT
    USING (public.lina_current_agent() IS NULL);
CREATE POLICY pending_agent ON permissions.mcp_installs
    USING (EXISTS (SELECT FROM permissions.decisions d WHERE d.decision_id = answer_id
        AND d.agent_id = public.lina_current_agent() AND d.kind = 'approval_answer' AND d.choice = 'approve'
        AND d.evidence->>'card' = approval_id::text));
GRANT SELECT, INSERT (approval_id, answer_id, client), UPDATE (pending) ON permissions.mcp_installs TO lina_app;
