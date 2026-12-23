import type { AgentTool } from "@lina-agent-runtime/agent-core";

export const BUILTIN_TOOL_NAMES = [
	"read",
	"bash",
	"kernel",
	"edit",
	"glob",
	"grep",
	"task",
	"wait",
	"todo",
	"web_search",
	"write",
] as const;

export type BuiltinToolName = (typeof BUILTIN_TOOL_NAMES)[number];

/** CLI help entry: summary and whether default settings activate the tool (`detected`: only when `detectedWhen` holds). */
export type BuiltinToolHelp =
	| { summary: string; defaultState: "on" | "off" }
	| { summary: string; defaultState: "detected"; detectedWhen: string };

/** Keyed by name so no tool ships without help; entry order is CLI help order (most-used first). */
export const BUILTIN_TOOL_HELP: Record<BuiltinToolName, BuiltinToolHelp> = {
	read: { summary: "Read files, directories, URLs, archives, and databases", defaultState: "on" },
	edit: { summary: "Edit files in place", defaultState: "on" },
	write: { summary: "Create or overwrite files", defaultState: "on" },
	bash: { summary: "Execute shell commands", defaultState: "on" },
	kernel: { summary: "Run code cells that keep their objects between calls", defaultState: "off" },
	grep: { summary: "Search file contents by regex", defaultState: "on" },
	glob: { summary: "Find files by glob pattern", defaultState: "on" },
	task: { summary: "Launch subagents for parallel work", defaultState: "on" },
	wait: { summary: "Wait for background jobs", defaultState: "on" },
	todo: { summary: "Track a todo list", defaultState: "on" },
	web_search: { summary: "Search the web", defaultState: "on" },
};

export const HIDDEN_TOOL_NAMES = ["yield"] as const;

export type HiddenToolName = (typeof HIDDEN_TOOL_NAMES)[number];

const CANONICAL_TOOL_NAMES: ReadonlySet<string> = new Set([...BUILTIN_TOOL_NAMES, ...HIDDEN_TOOL_NAMES]);

/** Canonicalize built-in IDs and legacy aliases. Leave plugin names unchanged. */
export function normalizeToolName(name: string): string {
	const lower = name.toLowerCase();
	if (lower === "search") return "grep";
	return CANONICAL_TOOL_NAMES.has(lower) ? lower : name;
}

/** Lowercased Claude Code tool names with an omp equivalent; Claude-only tools (`ExitPlanMode`, `KillShell`) have none. */
const CLAUDE_CODE_TOOL_NAMES: ReadonlyMap<string, BuiltinToolName> = new Map([
	["task", "task"],
	["agent", "task"],
	["bash", "bash"],
	["read", "read"],
	["notebookread", "read"],
	["ls", "read"],
	["webfetch", "read"],
	["skill", "read"],
	["write", "write"],
	["edit", "edit"],
	["multiedit", "edit"],
	["notebookedit", "edit"],
	["glob", "glob"],
	["grep", "grep"],
	["websearch", "web_search"],
	["todowrite", "todo"],
	["todoread", "todo"],
]);

/** Canonicalize a tool name written in the Claude Code dialect, falling back to {@link normalizeToolName}. */
export function normalizeClaudeCodeToolName(name: string): string {
	return CLAUDE_CODE_TOOL_NAMES.get(name.toLowerCase()) ?? normalizeToolName(name);
}

/** Normalize and deduplicate tool names while preserving first-seen order. */
export function normalizeToolNames(names: Iterable<string>): string[] {
	return [...new Set(Array.from(names, normalizeToolName))];
}

/**
 * Presentation order of an enabled tool set: built-ins keep their given order, then every other tool
 * sorted by name, so tool arrival order (MCP connects, extension registration) cannot change the
 * cached request prefix between launches (issue #20327).
 */
export function presentationOrder(names: readonly string[], builtIns: ReadonlySet<string>): string[] {
	const others = names.filter(name => !builtIns.has(name)).sort();
	return [...names.filter(name => builtIns.has(name)), ...others];
}

/** The name the model calls tool `name` by (its custom wire name when it declares one), for prompts that reference it. */
export function toolWireName(registry: ReadonlyMap<string, AgentTool>, name: string): string {
	const tool = registry.get(name);
	return typeof tool?.customWireName === "string" ? tool.customWireName : name;
}

/** MCP tool names carry the `mcp__<server>_<tool>` prefix minted by `createMCPToolName`. */
export function isMCPToolName(name: string): boolean {
	return name.startsWith("mcp__");
}
