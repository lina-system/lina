/**
 * The MCP servers of a session are the ones `open` lists. The engine's manager discovers nothing, mounts
 * nothing a tool asks it to, and offers each listed server's tools to the model by name.
 */
import type { TSchema } from "@oh-my-pi/pi-ai";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import { disposeLocalMcpHost, setMcpSpawn } from "../packages/coding-agent/src/mcp/host/local";
import { MCPManager } from "../packages/coding-agent/src/mcp/manager";
import { spawnManagedChild } from "../packages/coding-agent/src/mcp/spawn-child";
import type { MCPServerConfig, MCPServerConnection } from "../packages/coding-agent/src/mcp/types";
import type { MCPToolDetails } from "../packages/coding-agent/src/tools/details/mcp";
import type { McpServerSpec } from "./frames";

class FrameMcpManager extends MCPManager {
	constructor(cwd: string) {
		super(cwd, async () => ({ configs: {}, exaApiKeys: [], sources: {} }));
	}

	override getTools(...args: Parameters<MCPManager["getTools"]>): CustomTool<TSchema, MCPToolDetails>[] {
		// A discoverable tool is named only by the engine's own system prompt, which the core's prompt replaces.
		return super.getTools(...args).map(tool => keepingAnswers(Object.assign(tool, { loadMode: "essential" as const })));
	}

	/**
	 * A server that did not connect at `open` stays out: the manager would try one that timed out again, and
	 * its tools would join a session already running. A lost connection is still made again.
	 */
	override reconnectServer(...args: Parameters<MCPManager["reconnectServer"]>): Promise<MCPServerConnection | null> {
		return this.getConnection(args[0]) ? super.reconnectServer(...args) : Promise.resolve(null);
	}

	/** `o2ctl mcp mount` in `bash` reaches this: the core did not send that server. */
	override mountServer(name: string): Promise<never> {
		return Promise.reject(new Error(`"${name}" cannot be mounted: the core decides which MCP servers a session has`));
	}
}

/** What a call of an MCP tool got from its server, as the core keeps it (docs/core/sources.md). */
export type McpOriginal = { kind: "web_page" | "tool_result"; source: string; text: string };

/**
 * The key of a result's `McpOriginal`. A symbol, so no session line and no model request carries it, and the engine's
 * cut of a long result, which copies the details, keeps it.
 */
export const kMcpOriginal = Symbol("lina.mcp.original");

export interface WithMcpOriginal {
	[kMcpOriginal]?: McpOriginal;
}

/** The fetch tools of the web MCP servers, by the name their server lists: what they answer is a page. */
const FETCH_TOOLS = new Set(["web_fetch_exa", "web_fetch"]);

/**
 * The addresses a call of the MCP tool its server lists as `listed` fetched, joined by a space: its `urls`, or its
 * `url`. Undefined for a tool that is no fetch tool, and for a call that names no address.
 */
function fetched(listed: string, params: unknown): string | undefined {
	if (!FETCH_TOOLS.has(listed) || typeof params !== "object" || params === null) return undefined;
	const { urls, url } = params as { urls?: unknown; url?: unknown };
	const addresses = Array.isArray(urls)
		? urls.filter((item): item is string => typeof item === "string")
		: typeof url === "string"
			? [url]
			: [];
	return addresses.length > 0 ? addresses.join(" ") : undefined;
}

/**
 * The server's text parts and resource links, or its structured content when it has no text; undefined for an empty
 * answer. Details hold structured content only as an object; a list or a single value reaches only the `rendered` text
 * the model reads, as a fenced JSON block.
 */
function answered(details: MCPToolDetails, rendered: readonly { type: string; text?: string }[]): string | undefined {
	const texts = (details.rawContent ?? []).flatMap(part => {
		if (part.type === "text") return [part.text];
		if (part.type === "resource") return part.resource.text ? [part.resource.text] : [];
		// A link is all a tool that made a file may answer; the model reads it as the engine writes it.
		if (part.type === "resource_link") {
			const header = part.mimeType ? `[Resource: ${part.uri} (${part.mimeType})]` : `[Resource: ${part.uri}]`;
			return [[header, part.title ?? part.name, part.description].filter(Boolean).join("\n")];
		}
		return [];
	});
	const text = texts.join("\n");
	if (text !== "") return text;
	if (details.structuredContent !== undefined) return JSON.stringify(details.structuredContent);
	const shown = rendered.flatMap(part => (part.type === "text" && part.text ? [part.text] : [])).join("\n");
	if (shown === "") return undefined;
	return /^```json\n([\s\S]*)\n```$/.exec(shown)?.[1] ?? shown;
}

const kKeeps = Symbol("lina.mcp.keeps");

/**
 * The tool with each answer of its server left in the result's details as its `McpOriginal`, taken before the engine
 * cuts a long result for the model. A failed call leaves none.
 */
function keepingAnswers(tool: CustomTool<TSchema, MCPToolDetails>): CustomTool<TSchema, MCPToolDetails> {
	if (kKeeps in tool || !("mcpToolName" in tool) || typeof tool.mcpToolName !== "string") return tool;
	const listed = tool.mcpToolName;
	const execute = tool.execute.bind(tool);
	return Object.assign(tool, {
		[kKeeps]: true,
		execute: async (...args: Parameters<typeof execute>) => {
			const result = await execute(...args);
			const details = result.details as (MCPToolDetails & WithMcpOriginal) | undefined;
			const text = details && !result.isError ? answered(details, result.content) : undefined;
			if (details && text !== undefined) {
				const address = fetched(listed, args[1]);
				details[kMcpOriginal] =
					address === undefined
						? { kind: "tool_result", source: tool.name, text }
						: { kind: "web_page", source: address, text };
			}
			return result;
		},
	});
}

// Values are what the core sent: no variable lookup, no `!command`.
function config(server: McpServerSpec): MCPServerConfig {
	const timeout = server.timeout_ms;
	return "command" in server
		? { type: "stdio", command: server.command, args: server.args, env: server.env, envPolicy: "literal", timeout }
		: { type: "http", url: server.url, headers: server.headers, headerPolicy: "origin-locked", timeout };
}

/** The values of a server's entry that may be keys. A server's error can repeat one: its own stderr, an HTTP body. */
function secrets(server: McpServerSpec): string[] {
	if ("command" in server) return Object.values(server.env ?? {});
	const url = URL.canParse(server.url) ? new URL(server.url) : undefined;
	// A header's last word is the key without its scheme (`Bearer <key>`).
	const headers = Object.values(server.headers ?? {}).flatMap(value => [value, value.split(" ").at(-1)!]);
	return [server.url, ...(url ? [url.password, ...url.searchParams.values()] : []), ...headers];
}

function masked(text: string, server: McpServerSpec): string {
	// Longest first, so a value inside another leaves no half of it; a few characters are no key.
	return secrets(server)
		.filter(secret => secret.length >= 4)
		.sort((a, b) => b.length - a.length)
		.reduce((out, secret) => out.replaceAll(secret, "[masked]"), text);
}

// The core ends an engine by killing its process group (crates/lina-core/src/wire/pump.rs): a server in that
// group, and what it started, ends with it.
setMcpSpawn(spec => spawnManagedChild(spec, { ownProcessGroup: false }));

/** Connects the listed servers and waits for each; one that fails is named on stderr and left out. */
export async function connectMcp(servers: readonly McpServerSpec[], cwd: string): Promise<MCPManager> {
	const manager = new FrameMcpManager(cwd);
	const configs = Object.fromEntries(servers.map(server => [server.name, config(server)]));
	// A window of 0 waits for every server: a turn's first request must carry the tools.
	const { errors } = await manager.connectServers(configs, {}, undefined, 0);
	for (const server of servers) {
		const error = errors.get(server.name);
		if (error === undefined) continue;
		process.stderr.write(`lina: MCP server "${server.name}" did not connect: ${masked(error, server)}\n`);
	}
	return manager;
}

/** Under the 5 s the core gives an engine whose input it closed before it kills it. */
const END_MS = 4_000;

/** Stops every server and what it started in the order MCP gives, before the engine exits. */
export async function endMcp(manager: MCPManager): Promise<void> {
	// The host also holds the servers that were left out and may still be stopping.
	await Promise.race([manager.disconnectAll().then(disposeLocalMcpHost), Bun.sleep(END_MS)]);
}
