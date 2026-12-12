-- What an agent is allowed on one Desk file (lina#26): read it, or read and edit it. Permissions answers from these
-- rows each time a view is opened or written; a view's definition holds no access rule. A row is for one file as it
-- exists: `born` is the commit that put the file at its path, so another file that later takes the same path, and a
-- file that was moved, start with no row. `granted_by` is the owner's device, or `core` for a file the core made for
-- a view of that agent. A revocation sets `revoked_at`; a later allowance clears it. The event trigger (0014) gives
-- the table the agent policy; the core's own transactions, which name no agent, read and write every row.
-- Rollback: DROP TABLE permissions.desk_grants;
CREATE TABLE permissions.desk_grants (
    agent_id text NOT NULL REFERENCES world.agents (agent_id),
    repo text NOT NULL CHECK (repo <> ''),
    path text NOT NULL CHECK (path <> ''),
    born text NOT NULL CHECK (born <> ''),
    can text NOT NULL CHECK (can IN ('read', 'edit')),
    granted_by text NOT NULL CHECK (granted_by <> ''),
    granted_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    PRIMARY KEY (agent_id, repo, path, born)
);

CREATE POLICY lina_core_rows ON permissions.desk_grants
    USING (public.lina_current_agent() IS NULL)
    WITH CHECK (public.lina_current_agent() IS NULL);

GRANT SELECT, INSERT, UPDATE ON permissions.desk_grants TO lina_app;
