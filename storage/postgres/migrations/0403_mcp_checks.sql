-- What each agent last saw of an MCP server: the tools it listed, and a read it was allowed to make (lina#856).
-- A sign-in alone proves neither. No result of a read is kept.
-- `entry` is a hash of the server's entry, since the entry can hold keys.
-- Rollback: DROP TABLE permissions.mcp_checks;
CREATE TABLE permissions.mcp_checks (
    agent_id text NOT NULL REFERENCES world.agents (agent_id),
    route text NOT NULL CHECK (route <> ''),
    kind text NOT NULL CHECK (kind IN ('tools', 'read')),
    entry text NOT NULL,
    sign_in uuid,
    ok boolean NOT NULL,
    detail jsonb NOT NULL CHECK (jsonb_typeof(detail) = 'object'),
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    ok_at timestamptz,
    PRIMARY KEY (agent_id, route, kind)
);

-- An agent sees only its own rows (the rule every table with an agent_id gets). The core lists them all.
CREATE POLICY core_mcp_checks ON permissions.mcp_checks FOR SELECT USING (public.lina_current_agent() IS NULL);

GRANT SELECT, INSERT, UPDATE ON permissions.mcp_checks TO lina_app;
