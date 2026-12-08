/**
 * The MCP servers of a session are the ones `open` lists. The engine's manager discovers nothing, mounts
 * nothing a tool asks it to, and offers each listed server's tools to the model by name.
 */
import { MCPManager } from "../packages/coding-agent/src/mcp/manager";
import type { MCPServerConfig } from "../packages/coding-agent/src/mcp/types";
import type { McpServerSpec } from "./frames";

class FrameMcpManager extends MCPManager {
	constructor(cwd: string) {
		super(cwd, async () => ({ configs: {}, exaApiKeys: [], sources: {} }));
	}

	override getTools(...args: Parameters<MCPManager["getTools"]>): ReturnType<MCPManager["getTools"]> {
		// A discoverable tool is named only by the engine's own system prompt, which the core's prompt replaces.
		return super.getTools(...args).map(tool => Object.assign(tool, { loadMode: "essential" as const }));
	}

	/** `o2ctl mcp mount` in `bash` reaches this: the core did not send that server. */
	override mountServer(name: string): Promise<never> {
		return Promise.reject(new Error(`"${name}" cannot be mounted: the core decides which MCP servers a session has`));
	}
}

// Values are what the core sent: no variable lookup, no `!command`.
function config(server: McpServerSpec): MCPServerConfig {
	const timeout = server.timeout_ms;
	return "command" in server
		? { type: "stdio", command: server.command, args: server.args, env: server.env, envPolicy: "literal", timeout }
		: { type: "http", url: server.url, headers: server.headers, headerPolicy: "origin-locked", timeout };
}

/** Connects the listed servers and waits for each; one that fails is named on stderr and left out. */
export async function connectMcp(servers: readonly McpServerSpec[], cwd: string): Promise<MCPManager> {
	const manager = new FrameMcpManager(cwd);
	const configs = Object.fromEntries(servers.map(server => [server.name, config(server)]));
	// A window of 0 waits for every server: a turn's first request must carry the tools.
	const { errors } = await manager.connectServers(configs, {}, undefined, 0);
	for (const [name, error] of errors) process.stderr.write(`lina: MCP server "${name}" did not connect: ${error}\n`);
	return manager;
}
