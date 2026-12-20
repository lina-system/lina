-- Isolated upgrade fixture. Do not infer deliveries for earlier registrations.
CREATE TABLE permissions.mcp_results (
    registration_id uuid PRIMARY KEY REFERENCES permissions.mcp_registrations,
    answer_id bigint NOT NULL UNIQUE,
    client text NOT NULL,
    pending boolean NOT NULL DEFAULT true
);
ALTER TABLE permissions.mcp_results ENABLE ROW LEVEL SECURITY;
CREATE POLICY pending_list ON permissions.mcp_results FOR SELECT
    USING (public.lina_current_agent() IS NULL);
CREATE POLICY pending_agent ON permissions.mcp_results
    USING (EXISTS (SELECT FROM permissions.decisions d WHERE d.decision_id = answer_id
        AND d.agent_id = public.lina_current_agent() AND d.kind = 'approval_answer'
        AND d.evidence->>'card' = registration_id::text))
    WITH CHECK (NOT pending);
GRANT SELECT, UPDATE(pending) ON permissions.mcp_results TO lina_app;
