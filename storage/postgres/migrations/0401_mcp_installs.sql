-- Rollback: DROP TABLE permissions.mcp_installs;
-- An approved connection that is not saved yet. The approval opens the row; the registration, its refusal, or a later
-- approval or removal of the same connection closes it.
-- Earlier approvals get no row: whether they were saved must not be inferred.
CREATE TABLE permissions.mcp_installs (
    approval_id uuid PRIMARY KEY,
    answer_id bigint NOT NULL UNIQUE,
    agent_id text NOT NULL,
    client text NOT NULL,
    proposal jsonb NOT NULL CHECK (jsonb_typeof(proposal) = 'object'),
    opened_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    pending boolean NOT NULL DEFAULT true
);
ALTER TABLE permissions.mcp_installs ENABLE ROW LEVEL SECURITY;
CREATE POLICY list ON permissions.mcp_installs FOR SELECT
    USING (public.lina_current_agent() IS NULL OR agent_id = public.lina_current_agent());
CREATE POLICY open ON permissions.mcp_installs FOR INSERT
    WITH CHECK (agent_id = public.lina_current_agent() AND EXISTS (SELECT FROM permissions.decisions d
        WHERE d.decision_id = answer_id AND d.agent_id = mcp_installs.agent_id AND d.kind = 'approval_answer'
            AND d.choice = 'approve' AND d.evidence->>'card' = approval_id::text));
CREATE POLICY close ON permissions.mcp_installs FOR UPDATE
    USING (agent_id = public.lina_current_agent()) WITH CHECK (NOT pending);
GRANT SELECT, INSERT (approval_id, answer_id, agent_id, client, proposal), UPDATE (pending)
    ON permissions.mcp_installs TO lina_app;
