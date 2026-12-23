import type { ToolLoadMode } from "@lina-agent-runtime/agent-core";

/**
 * Built-in tools whose classes declare `loadMode = "essential"`: always top-level (`bash` carries tool
 * commands, `read` serves `help://` docs). Kept in sync with the classes by `essential-tools.test.ts`.
 */
export const ESSENTIAL_BUILTIN_TOOL_NAMES: Record<string, true> = {
	read: true,
	write: true,
	bash: true,
	kernel: true,
	edit: true,
	glob: true,
	task: true,
	wait: true,
};

/**
 * A tool's load mode at an adapter boundary (extension, SDK, RPC): `declared` wins; otherwise essential
 * built-ins stay `"essential"` so a UI-only re-register never demotes them (issue #5764).
 */
export function defaultLoadModeForToolName(name: string, declared?: ToolLoadMode): ToolLoadMode {
	if (declared) return declared;
	return name in ESSENTIAL_BUILTIN_TOOL_NAMES ? "essential" : "discoverable";
}
