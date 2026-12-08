-- The MCP servers each agent may use, by their names in mcp.json. None unless `agent set --mcp-servers` names them.
-- Rollback: ALTER TABLE memory.agents DROP COLUMN mcp_servers;
ALTER TABLE memory.agents ADD COLUMN IF NOT EXISTS mcp_servers text[] NOT NULL DEFAULT '{}';
