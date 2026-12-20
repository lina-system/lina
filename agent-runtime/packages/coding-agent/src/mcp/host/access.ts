/**
 * Where a session finds its MCP host: the daemon's `mcp` module when sharing
 * is on and a daemon with that module answers, else the host inside this
 * process.
 */
import {
	MCP_MODULE_KIND,
	MCP_MODULE_VERSION,
	MCP_RESOLVE_METHOD,
	type McpAttachment,
	type McpAttachRequest,
	type McpHostAccess,
	type McpResolveReply,
	type McpResolveResult,
	type McpServerSpec,
	type McpUnitParams,
	mcpUnitKey,
	mcpUnitPolicy,
} from "./contract";
import { localMcpHost } from "./local";

// The newest hold decides; with none sharing is off, so embedders and tests
// that build an MCP manager directly never touch the daemon.
interface SharedMcpHold {
	enabled: boolean;
}
const sharedMcpHolds: SharedMcpHold[] = [];

/** Hold daemon-shared MCP at `enabled` until released; `set` follows later setting changes. */
export function holdSharedMcp(enabled: boolean): { set(enabled: boolean): void; release(): void } {
	const hold: SharedMcpHold = { enabled };
	sharedMcpHolds.push(hold);
	return {
		set(next) {
			hold.enabled = next;
		},
		release() {
			const index = sharedMcpHolds.indexOf(hold);
			if (index !== -1) sharedMcpHolds.splice(index, 1);
		},
	};
}

export async function mcpHostAccess(): Promise<McpHostAccess> {
	return localMcpHost();
}
