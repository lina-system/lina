-- Rollback: DROP TABLE permissions.mcp_registrations;
CREATE TABLE permissions.mcp_registrations (
    registration_id uuid PRIMARY KEY REFERENCES goals.todos (todo_id),
    agent_id text NOT NULL REFERENCES world.agents (agent_id),
    route text NOT NULL CHECK (route <> ''),
    account text NOT NULL CHECK (account <> ''),
    url text NOT NULL CHECK (url <> ''),
    oauth jsonb NOT NULL CHECK (jsonb_typeof(oauth) = 'object'),
    registered_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    revoked_at timestamptz
);

CREATE UNIQUE INDEX mcp_active_name ON permissions.mcp_registrations (route) WHERE revoked_at IS NULL;
CREATE UNIQUE INDEX mcp_active_account ON permissions.mcp_registrations (url, account) WHERE revoked_at IS NULL;

GRANT SELECT ON permissions.mcp_registrations TO lina_app;
