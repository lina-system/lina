import type { Agent, AgentPreModelCallStop, AgentToolResult } from "@lina-agent-runtime/agent-core";
import type { Tool } from "@lina-agent-runtime/ai";
import { type BaseType, type FluentType, type } from "@lina-agent-runtime/schema";
import { $env, isRecord } from "@lina-agent-runtime/utils";
import type { ServiceTierInheritSettingValue } from "../config/service-tier";
import type { CustomTool } from "../extensibility/custom-tools/types";
import type { AgentSessionEvent } from "../session/agent-session";
import type { ConfiguredThinkingLevel } from "../utils/render-utils";
import type { AgentSource, SingleResult, TaskSize } from "./task-details";

export { TASK_SUBAGENT_LIFECYCLE_CHANNEL, TASK_SUBAGENT_PROGRESS_CHANNEL } from "./session-observer-registry";
export type { SubagentLifecyclePayload, SubagentProgressPayload, SubagentRunEnd } from "./session-observer-registry";

const parsePositiveInt = (value: string | undefined, fallback: number): number => {
	const parsed = value ? Number.parseInt(value, 10) : Number.NaN;
	return !Number.isNaN(parsed) && parsed > 0 ? parsed : fallback;
};

/** Maximum output bytes per agent. */
export const MAX_OUTPUT_BYTES = parsePositiveInt($env.PI_TASK_MAX_OUTPUT_BYTES, 500_000);
/** Maximum output lines per agent. */
export const MAX_OUTPUT_LINES = parsePositiveInt($env.PI_TASK_MAX_OUTPUT_LINES, 5000);
/** EventBus channel for raw subagent events. */
export const TASK_SUBAGENT_EVENT_CHANNEL = "task:subagent:event";

export interface SubagentEventPayload {
	id: string;
	event: AgentSessionEvent;
	size?: TaskSize;
	reasoningEffort?: string;
}

// Keep explicit: ArkType serializes `unknown` as a boolean subschema, which llama.cpp grammars reject.
const outputSchemaInputSchema = type("object | boolean | string | null");
// Coarse per-spawn thinking effort; must stay in sync with TASK_EFFORTS in ../thinking.
const effortRule = '"lo" | "med" | "hi"' as const;
const TASK_AGENT_NAME_PATTERN = /^[A-Za-z0-9_-]+$/;

/**
 * Keep a batch item's `model` key through undeclared-key deletion: argument
 * validation re-attaches only root keys, so without this an undeclared
 * `tasks[].model` (per-call model disabled) is deleted before execute()
 * instead of reaching the preflight refusal, leaving the child on its own
 * model while the caller believes it pinned another. Other stale item keys are
 * still deleted, and the wire schema is unchanged.
 */
function keepItemModelKey<T, I>(item: FluentType<T, I>): FluentType<unknown, I> {
	return item.onUndeclaredKey("ignore").pipe((input: unknown): unknown => {
		const out: unknown = item(input);
		if (out instanceof type.errors || !isRecord(out) || !isRecord(input)) return out;
		if (Object.hasOwn(input, "model") && !Object.hasOwn(out, "model")) out.model = input.model;
		return out;
	});
}

function guardBatchAgent(schema: BaseType): BaseType {
	// Inspect before undeclared-key deletion can erase the requested top-level agent.
	return schema.in
		.narrow((params, ctx) => {
			if (params !== null && typeof params === "object" && Object.hasOwn(params, "agent")) {
				return ctx.reject("a batch with `agent` specified in `tasks[].agent`, not at the top level");
			}
			return true;
		})
		.pipe(schema);
}

interface TaskSchemaOptions {
	isolationEnabled: boolean;
	batchEnabled: boolean;
	effortEnabled?: boolean;
	sizeEnabled?: boolean;
	evalToolsEnabled?: boolean;
	structured?: boolean;
	steps?: boolean;
	defaultAgent?: string;
	perCallModel?: boolean;
	again?: boolean;
	detach?: boolean;
}

function buildTaskSchema(
	options: Required<Omit<TaskSchemaOptions, "sizeEnabled">> & { sizeEnabled: boolean },
): BaseType {
	const trimmed = options.defaultAgent.trim();
	const agent = TASK_AGENT_NAME_PATTERN.test(trimmed) ? `string = '${trimmed}'` : "string";
	const detachField = options.detach ? { "detach?": "boolean" } : {};
	const isolatedField = options.isolationEnabled ? { "isolated?": "boolean" } : {};
	const itemFields = {
		"name?": "string",
		agent,
		...(options.steps ? { steps: "string[]" } : { task: "string" }),
		solutionSpace: "string",
		...(options.effortEnabled && { "effort?": effortRule }),
		...(options.structured && { "outputSchema?": outputSchemaInputSchema, "schemaMode?": '"permissive" | "strict"' }),
		...(options.evalToolsEnabled && { "tools?": "string[]" }),
		// `model` is declared only when the caller may send it: a per-call selector
		// while `task.perCallModel` allows task calls. An undeclared `model` still
		// reaches preflight (root keys survive lenient validation; batch items keep
		// it via keepItemModelKey) and is refused there.
		...(options.perCallModel && { "model?": "string" }),
		...(options.sizeEnabled && { "size?": '"S" | "M" | "L"' }),
		...(options.again && { "again?": "string" }),
	};
	if (!options.batchEnabled) {
		return type.raw({ ...itemFields, ...detachField, ...isolatedField, "+": "delete" });
	}
	return guardBatchAgent(
		type.raw({
			context: "string",
			...detachField,
			tasks: keepItemModelKey(type.raw({ ...itemFields, ...isolatedField, "+": "delete" })).array(),
			"+": "delete",
		}),
	);
}

const taskSchemaCache = new Map<string, BaseType>();

/** Build (and cache) the task wire schema for the current settings and spawn policy. */
export function getTaskSchema(options: TaskSchemaOptions): TaskToolSchemaInstance {
	const resolved = {
		isolationEnabled: options.isolationEnabled,
		batchEnabled: options.batchEnabled,
		defaultAgent: options.defaultAgent ?? "task",
		effortEnabled: options.effortEnabled ?? false,
		sizeEnabled: options.sizeEnabled ?? false,
		evalToolsEnabled: options.evalToolsEnabled ?? true,
		structured: options.structured ?? true,
		steps: options.steps ?? false,
		perCallModel: options.perCallModel ?? false,
		again: options.again ?? false,
		detach: options.detach ?? false,
	};
	const key = `${resolved.sizeEnabled}:${resolved.isolationEnabled}:${resolved.batchEnabled}:${resolved.effortEnabled}:${resolved.evalToolsEnabled}:${resolved.structured}:${resolved.steps}:${resolved.perCallModel}:${resolved.again}:${resolved.detach}:${resolved.defaultAgent}`;
	let schema = taskSchemaCache.get(key);
	if (!schema) {
		schema = buildTaskSchema(resolved);
		taskSchemaCache.set(key, schema);
	}
	return schema;
}

export const taskItemSchema = type({
	"name?": "string",
	agent: "string = 'task'",
	task: "string",
	solutionSpace: "string",
	"outputSchema?": outputSchemaInputSchema,
	"schemaMode?": '"permissive" | "strict"',
	"tools?": "string[]",
	"+": "delete",
});

export const taskSchema = type({
	"name?": "string",
	agent: "string = 'task'",
	task: "string",
	solutionSpace: "string",
	"outputSchema?": outputSchemaInputSchema,
	"schemaMode?": '"permissive" | "strict"',
	"tools?": "string[]",
	"isolated?": "boolean",
	"+": "delete",
});

/** Active task tool parameter schema for the current isolation / batch flags. */
export type TaskToolSchemaInstance = typeof taskSchema | BaseType;

/** Whether an agent at `taskDepth` may still spawn children (`maxRecursionDepth < 0` disables cap). */
export function canSpawnAtDepth(maxRecursionDepth: number, taskDepth: number): boolean {
	return maxRecursionDepth < 0 || taskDepth < maxRecursionDepth;
}

/** Host-owned subagent runtime interface (e.g. LINA core). */
export interface HostedSubagents {
	modelForSize?(size?: TaskSize): string;
	readonly agents: readonly AgentDefinition[];
	systemPrompt(role: string, context: string): string[];
	readonly customTools: readonly CustomTool[];
	beforeRequest(
		id: string,
		agent: Agent,
		signal?: AbortSignal,
	): Promise<AgentPreModelCallStop | undefined> | AgentPreModelCallStop | undefined;
	toolCatalog?(
		tools: readonly Pick<CustomTool, "name" | "loadMode" | "mcpServerName">[],
	): { search: CustomTool; toolsForRequest(tools: Tool[]): Tool[] } | undefined;
	boundToolResult?(result: AgentToolResult<unknown>): AgentToolResult<unknown>;
	readonly parts?: HostedParts;
	detachTask?(request: DetachTaskRequest, signal?: AbortSignal): Promise<{ jobId?: string; error?: string }>;
}

export interface DetachTaskRequest {
	call: string;
	label: string;
	task: string;
	context: string;
	agent?: string;
	agentPrompt?: string;
	size?: TaskSize;
}

export interface PartSpot {
	call: string;
	index: number;
}

export interface PartPlan {
	agent?: string;
	model?: string;
	assignment?: string;
	/** Remaining part budget, overriding `task.maxRuntimeMs`. */
	maxRuntimeMs?: number;
}

/** The host does not run an item; its message is the item's result. */
export class PartRefused extends Error {}

export interface HostedParts {
	plan(item: { agent?: string; task: string; again?: string; size?: TaskSize }, spot: PartSpot): PartPlan | undefined;
	settled(result: SingleResult | undefined, spot: PartSpot, signal?: AbortSignal): Promise<PartPlan | undefined>;
}

/** Offered agents: the host's first, then discovered ones not shadowed by name. */
export function offeredAgents(
	found: readonly AgentDefinition[],
	hosted: HostedSubagents | undefined,
): AgentDefinition[] {
	if (!hosted || hosted.agents.length === 0) return [...found];
	const names = new Set(hosted.agents.map(agent => agent.name));
	return [...hosted.agents, ...found.filter(agent => !names.has(agent.name))];
}

/** Agent definition (bundled or discovered). */
export interface AgentDefinition {
	name: string;
	description: string;
	systemPrompt: string;
	tools?: string[];
	spawns?: string[] | "*";
	model?: string[];
	thinkingLevel?: ConfiguredThinkingLevel;
	serviceTier?: ServiceTierInheritSettingValue;
	output?: unknown;
	blocking?: boolean;
	/** Keeps this agent's `output` schema and `yield` tool even when `task.structured` is off. */
	structured?: boolean;
	autoloadSkills?: string[];
	readSummarize?: boolean;
	memory?: boolean;
	prewalk?: boolean | string;
	advisor?: boolean | string;
	source: AgentSource;
	filePath?: string;
}
