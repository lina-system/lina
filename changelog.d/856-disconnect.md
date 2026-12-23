### Added

- Disconnect an MCP account for every agent at once, or take an MCP server from one agent, with `POST /mcp/connections/disconnect` and `POST /mcp/connections/remove` (lina#856)
- Show before that which agents, tools, waiting goal steps and other sign-ins it affects, with `GET /mcp/connections/impact` (lina#856)
- List each MCP sign-in that was ended and what is left to do about it in `GET /mcp/connections` (lina#856)
- Check after an MCP sign-in ends whether the server still takes its old access token, and try again with `POST /mcp/ended/{id}/check` (lina#856)
- Revoke the old access of an ended MCP sign-in at its provider with `POST /mcp/ended/{id}/revoke`, when the provider offers it. Nothing is sent once an account that the revocation could end was signed in again (lina#856)
