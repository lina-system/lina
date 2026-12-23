-- What each agent last saw of an MCP server: the tools it listed, and a read it was allowed to make (lina#856).
-- A sign-in alone proves neither. No result of a read is kept.
-- Rollback: DROP TABLE permissions.mcp_checks;
CREATE TABLE permissions.mcp_checks (
    agent_id text NOT NULL REFERENCES world.agents (agent_id),
    route text NOT NULL CHECK (route <> ''),
    kind text NOT NULL CHECK (kind IN ('tools', 'read')),
    sign_in uuid,
    ok boolean NOT NULL,
    detail jsonb NOT NULL CHECK (jsonb_typeof(detail) = 'object'),
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    ok_at timestamptz,
    PRIMARY KEY (agent_id, route, kind)
);

GRANT SELECT, INSERT, UPDATE ON permissions.mcp_checks TO lina_app;
