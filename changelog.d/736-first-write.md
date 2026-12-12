### Fixed

- What the engine keeps on disk for a conversation is masked before its first write, or is not written: the saved copy of a long command output is held in memory until the command ends and written once, masked, and a result whose full output was not kept says so. A file tool's text written to `local://` and a text blob an MCP tool returns are masked before they are written; other media an MCP tool returns is not written. The core checks these files every hour and removes each one at the first check a day or more after its last write, so a file stays at most 25 hours (lina#736).
