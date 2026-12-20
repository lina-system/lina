import { type } from "@lina-agent-runtime/schema";
import type { Tool } from "@lina-agent-runtime/ai";
import { prompt } from "@lina-agent-runtime/utils";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import { TOOL_SEARCH } from "./frames";
import description from "./tool-search.md" with { type: "text" };

const parameters = type({ query: "string" });

export function isToolSearch(tool: Pick<Tool, "name" | "parameters">): boolean {
	return tool.name === TOOL_SEARCH && tool.parameters === parameters;
}

type Origin = { kind: "host" } | { kind: "connector"; server: string };
export const kDiscovery = Symbol("lina.discovery");
export type Discovery = { [kDiscovery]: Extract<Origin, { kind: "connector" }> };

export function toolCatalog(tools: readonly Pick<CustomTool, "name" | "loadMode" | "mcpServerName">[]) {
	const origins = new Map<string, Origin>();
	for (const tool of tools) {
		if (tool.loadMode !== "discoverable") continue;
		origins.set(tool.name, tool.mcpServerName === undefined ? { kind: "host" } : { kind: "connector", server: tool.mcpServerName });
	}
	const names = [...origins.keys()].sort();
	if (!names.length) return undefined;
	const schemas = new Map<string, Tool>();
	let listed: Tool[] | undefined;
	const search: CustomTool<typeof parameters> = {
		name: TOOL_SEARCH, label: "Find a tool", approval: "read", parameters,
		description: prompt.render(description, { names: names.join(", ") }).trim(),
		async execute(_id, { query }) {
			const needle = query.trim().toLowerCase();
			const words = needle.split(/\s+/);
			const exact = schemas.get(query.trim());
			const matches = exact ? [exact] : [...schemas.values()].filter(tool => {
				const text = `${tool.name} ${tool.description}`.toLowerCase();
				return needle && words.every(word => text.includes(word));
			});
			const result = matches.length === 1 ? matches[0] : { matches: matches.map(tool => tool.name) };
			const connector = matches.map(tool => origins.get(tool.name)).find(origin => origin?.kind === "connector");
			return {
				content: [{ type: "text", text: JSON.stringify(result) }],
				...(connector && { details: { [kDiscovery]: connector } satisfies Discovery }),
			};
		},
	};
	return {
		search,
		toolsForRequest(all: Tool[]) {
			if (!listed) {
				const byName = new Map(all.map(tool => [tool.name, tool]));
				for (const name of names) {
					const tool = byName.get(name);
					if (tool) schemas.set(name, tool);
				}
				listed = all.filter(tool => !schemas.has(tool.name));
			}
			return listed;
		},
	};
}
