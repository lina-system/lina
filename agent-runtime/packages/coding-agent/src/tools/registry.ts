import type { AgentOptions, AgentTelemetryConfig, AgentTool, AgentToolContext } from "@lina-agent-runtime/agent-core";
import type { ToolConversationState } from "./tool-state";
import type { FetchImpl, ImageContent, Message, Model, ServiceTierByFamily, ToolChoice } from "@lina-agent-runtime/ai";
import { logger } from "@lina-agent-runtime/utils";
import type { NamedSecretEntry } from "../secrets/obfuscator";
import type { AsyncJobManagerApi } from "../async/job-manager";
import type { NotifyBatch } from "../async/notify";
import type { Rule } from "../capability/rule";
import type { EffectiveExtensionRoots } from "../capability/types";
import type { PromptTemplate } from "../config/prompt-templates";
import type { Settings } from "../config/settings";
import { EditTool } from "../edit";
import type { ToolPathWithSource } from "../extensibility/custom-tools";
import type {
	BeforeSubagentSpawnEvent,
	BeforeSubagentSpawnEventResult,
	PreparedExtension,
	TodoBackendChange,
} from "../extensibility/extensions/types";
import type { Skill, SkillRediscoveryHost } from "../extensibility/skills";
import type { LocalProtocolOptions } from "../internal-urls";
import type { MCPManagerApi, MCPToolScope } from "../mcp";
import type { AgentLifecycleApi } from "../registry/agent-lifecycle";
import type { AgentRegistryApi } from "../registry/agent-registry";
import type { AgentSessionHandle } from "../session/agent-session-handle";
import type { ArtifactManagerApi } from "../session/artifacts";
import type { PromptCacheEntry } from "../session/cache-warmer";
import type { AsyncNotifyEntry, AsyncNotifySource } from "../session/async-notify";
import type { ClientBridge } from "../session/client-bridge";
import type { CostGateApi } from "../session/cost-gate";
import type { CustomMessage } from "../session/messages";
import type { UsageStatistics } from "../session/session-entries";
import type { SessionManager } from "../session/session-manager";
import type { ToolChoiceQueue } from "../session/tool-choice-queue";
import { TaskTool } from "../task";
import type { PerCallModelAdvertisement } from "../task/model-approval";
import type { AgentOutputManager } from "../task/output-manager";
import { type AgentDefinition, canSpawnAtDepth, type HostedSubagents } from "../task/types";
import type { WorkPoolYieldItem } from "../task/workpool-yield";
import type { EventBus } from "../utils/event-bus";
import { WebSearchTool } from "../web/search";
import type { WorkspaceTree } from "../workspace-tree";
import { BashTool } from "./bash";
import { type BuiltinToolName, type HiddenToolName, normalizeToolName, normalizeToolNames } from "./builtin-names";
import { GlobTool } from "./glob";
import { GrepTool } from "./grep";
import { isSessionIrcEnabled } from "../irc/messaging";
import { wrapToolWithMetaNotice } from "./output-meta";
import { KernelTool } from "./kernel";
import { ReadTool } from "./read";
import { TodoTool } from "./todo";
import { WriteTool } from "./write";
import { WaitTool } from "./wait";
import { isMountableAsToolCommand, resolveToolCommand, type ToolCommandState } from "./tool-commands";
import { YieldTool } from "./yield";
import {
	cfgAsyncEnabled,
	cfgGlobEnabled,
	cfgGrepEnabled,
	cfgKernelEnabled,
	cfgLaunchEnabled,
	cfgTodoEnabled,
	cfgToolsCommands,
	cfgWebSearchEnabled,
} from "./settings";
import { cfgBashEnabled } from "../exec/settings";
import { cfgEditMode } from "../edit/settings";
import { cfgTaskMaxRecursionDepth } from "../task/settings";
import type { StructuredSubagentSchemaMode } from "../task/task-details";
import type { TodoApplyOutcome, TodoPhase } from "./details/todo";

/** Tool type (AgentTool from pi-ai) */
export type Tool = AgentTool<any, any, any>;

export type ContextFileEntry = {
	path: string;
	content: string;
	depth?: number;
};

/** Image attachment handle exposed to tools for user-facing labels such as `Image #1`. */
export type ImageAttachmentEntry = {
	label: string;
	uri: string;
	image: ImageContent;
	/** Absent when the session holds the image only in memory. */
	sourcePath?: string;
};

/**
 * A late LSP diagnostics result that arrived after the edit/write tool already
 * returned. Surfaced to the model and the transcript via
 * {@link ToolSession.queueDeferredDiagnostics}, batched through the session
 * yield queue like background-job results.
 */
export interface DeferredDiagnosticsEntry {
	/** Absolute path the diagnostics belong to (the renderer shortens it). */
	path: string;
	/** One-line severity summary, e.g. "2 errors". */
	summary: string;
	/** Formatted, ready-to-display diagnostic lines. */
	messages: string[];
	/** True when any message is error severity. */
	errored: boolean;
	/**
	 * Evaluated at injection time (in the dispatcher's stale check): drop the entry
	 * when a newer mutation to the same file has superseded it, so the model never
	 * sees diagnostics for stale content.
	 */
	isStale(): boolean;
}

/** A file write reported through {@link ToolSession.recordFileChange}. */
export interface FileChangeReport {
	/** Absolute path. */
	path: string;
	/** Reporting tool (`edit`, `write`, `ast_edit`, `task`, `bash`, `eval`). */
	tool: string;
	before: string | null;
	after: string | null;
	/** Agent whose work this is, when not the reporting session's own (isolated subagent merge-back). */
	agent?: { agent: string; parent?: string };
}

/** The result of work a tool call left running, on its way to the model ({@link ToolSession.deliverBackground}). */
export interface BackgroundDelivery {
	id: string;
	/** Results that reach the model together come in this order. */
	order: number;
	label: string;
	status: "completed" | "failed";
	text: string;
	/** When the work ended, in ms since the epoch. */
	observedAt: number;
	/** The model got the result another way meanwhile. */
	isStale(): boolean;
}

/** Session context for tool factories */
export interface ToolSession {
	onCommandStarted?: ((call: string, until: number | null) => void) | undefined;
	/**
	 * Hands the model a background result at the next tool boundary; settles once it has it, and rejects when the turn
	 * ended first. Absent where the host has no such way.
	 */
	deliverBackground?: ((result: BackgroundDelivery) => Promise<void>) | undefined;
	/** Current working directory */
	cwd: string;
	/** Cost gate of the session tree, forwarded to subagents. */
	costGate?: CostGateApi;
	/** Additional workspace directories beyond cwd (multi-root), forwarded to subagents. */
	additionalDirectories?: string[];
	/** Whether UI is available */
	hasUI: boolean;
	/** Whether `ask` can reach a human. Defaults to `hasUI`. */
	canPromptUser?: boolean;
	/** Keep `ask` in a headless fork's roster; execution still requires UI. */
	advertiseHeadlessAsk?: boolean;
	/** The user approves `cfg://` writes for this session (top-level TUI session only). */
	settingsApproval?: boolean;
	/**
	 * Replies render in omp's own transcript (the top-level interactive session, terminal or Tern);
	 * false for print, RPC, ACP, and subagent sessions. See `CreateAgentSessionOptions.tuiTranscript`.
	 */
	tuiTranscript?: boolean;
	/** Whether this session has begun disposal. */
	isDisposed?: () => boolean;
	/**
	 * Suppress the spawn specialization/coordination advisory appended to `task`
	 * results. Set by internal/programmatic callers (e.g. the commit agent's
	 * file-analysis fan-out) whose results are consumed by code — not by a model
	 * orchestrating further spawns — so the nudge would only be noise.
	 */
	suppressSpawnAdvisory?: boolean;
	/** Optional fetch implementation injected into the URL read pipeline (tests, proxies). Defaults to global fetch. */
	fetch?: FetchImpl;
	/** Provider credential resolver forwarded unchanged to restricted child sessions. */
	getApiKey?: AgentOptions["getApiKey"];
	/** Current session whose stored credential affinities should seed a child session. */
	getCredentialSourceSessionId?: () => string | undefined;
	/** Skip subprocess-kernel availability checks and warmup */
	skipPythonPreflight?: boolean;
	/** Pre-loaded context files (AGENTS.md, etc) */
	contextFiles?: ContextFileEntry[];
	/** No context files beyond `contextFiles`, not even for additional workspace roots (forwarded to subagents) */
	noContextFiles?: boolean;
	/** Pre-loaded workspace tree (forwarded to subagents to skip re-scanning) */
	workspaceTree?: WorkspaceTree;
	/** Pre-loaded skills */
	skills?: readonly Skill[];
	/** Skill names an extension hid from the session's `<skills>` listing; subagents inherit them as hidden. */
	hiddenSkillNames?: ReadonlySet<string>;
	/**
	 * Frozen skill-URI hint visibility: snapshot taken at the last system-prompt
	 * rebuild. Tools with a provider-side `skill://` hint read this instead of
	 * the live `skillful` setting so the tool prefix stays byte-stable between
	 * rebuilds (mid-session `/skillful` toggles ride the prompt, not the prefix).
	 */
	skillHintVisible?: boolean;
	/**
	 * Frozen `find` availability for the `grep`/`glob`/`bash` hints: snapshot
	 * taken at the last system-prompt rebuild, so withdrawing `find` mid-session
	 * (a judge rejection under `find.enabled: auto`) leaves the tool prefix
	 * byte-stable. Undefined outside a managed session; tools then read
	 * {@link isToolActive}.
	 */
	findHintVisible?: boolean;
	/** Rediscover live session skills after a tool mutates their backing files. */
	refreshSkills?: () => Promise<void>;
	/** The session as the holder `skill://` rediscovers through when a skill's files are gone. */
	skillRediscoveryHost?: () => SkillRediscoveryHost;
	/** Pre-loaded prompt templates */
	promptTemplates?: PromptTemplate[];
	/** Pre-loaded rules (forwarded to subagents to skip re-discovery). */
	rules?: Rule[];
	/**
	 * This session's agent-scoped applicable rule set — rulebook + always-apply
	 * + triggered TTSR rules, already bucketed against this session's `agents`
	 * frontmatter. Distinct from {@link rules} (the full unfiltered discovery
	 * result forwarded to children): this is what `rule://` resolution needs so
	 * a subagent-only rule stays readable from inside that subagent, instead of
	 * only from the top-level session's process-global snapshot.
	 */
	activeRules?: readonly Rule[];
	/**
	 * Pre-discovered extension source paths. Forwarded to subagents so they
	 * skip the FS scan but still re-bind extensions to their own session-scoped
	 * `ExtensionAPI` (cwd, eventBus, runtime). Inline extension factories
	 * (`<inline-N>`) are NOT included — those are session-local.
	 */
	extensionPaths?: string[];
	/** Imported extension factories safe to rebind in child sessions. */
	preparedExtensions?: PreparedExtension[];
	/**
	 * Session-local extension roots for task-tool construction and post-startup
	 * sub-discovery: explicit SDK roots, discovery mode, and configured
	 * `extensions:`. A provider (not a stored value) so it is materialized live
	 * per discovery call — a runtime override or settings reload is reflected,
	 * never a construction-time snapshot. Keeps the task surface byte-identical
	 * to the scoped load. A standalone function, never a `this`-bound method:
	 * subagents forward it as is, and a parked subagent keeps it for revival
	 * after its parent is gone.
	 */
	effectiveExtensionRoots?: () => EffectiveExtensionRoots;
	/**
	 * Pre-discovered custom-tool source paths from `.omp/tools/`, `.claude/tools/`,
	 * plugins, etc. Forwarded to subagents so they skip the FS scan but still
	 * re-bind tools to their own session-scoped `CustomToolAPI`.
	 */
	customToolPaths?: ToolPathWithSource[];
	/** Whether LSP integrations are enabled */
	enableLsp?: boolean;
	/** Whether LSP is limited to navigation and diagnostics. */
	lspReadOnly?: boolean;
	/** Whether this invocation may expose IRC. `false` removes it even for subagents. */
	enableIrc?: boolean;
	/**
	 * Whether MCP capabilities may be forwarded to child sessions. `false`
	 * prohibits inherited-manager and process-global MCP fallback.
	 */
	enableMCP?: boolean;
	/** Whether an edit-capable tool is available in this session (controls hashline output) */
	hasEditTool?: boolean;
	/** Event bus for tool/extension communication */
	eventBus?: EventBus;
	/**
	 * Root-scoped bus for `task:subagent:*` observability frames. The root
	 * session creates it; every spawned subagent session inherits it, so RPC
	 * and HUD surfaces see spawns at any depth without crossing into another
	 * root session's traffic.
	 */
	subagentEventBus?: EventBus;
	/** Output schema for structured completion (subagents). */
	outputSchema?: unknown;
	/** Enforcement policy for {@link outputSchema}; defaults to legacy permissive behavior. */
	outputSchemaMode?: StructuredSubagentSchemaMode;
	/** Whether to include the yield tool by default */
	requireYieldTool?: boolean;
	/** Session starts with a prewalk hand-off armed. Keeps `todo` in yield-gated
	 *  (subagent) registries: the prewalk plan nudge + todo gate need it. */
	prewalkArmed?: boolean;
	/**
	 * Constrain the active set to the caller's explicit built-in names (plus a
	 * required yield tool). Suppresses automatic tool-set expansion.
	 */
	restrictToolNames?: boolean;
	/** Restricted session that admits its bound extensions' tools; restricted task subagents inherit it. */
	allowRestrictedExtensionTools?: boolean;
	/** Task recursion depth (0 = top-level, 1 = first child, etc.) */
	taskDepth?: number;
	/** Set where a host runs this session's subagents as the session narrowed. */
	hostedSubagents?: HostedSubagents;
	/**
	 * This session is a `/tan` fork. Its wait guidance keeps waiting while the
	 * assignment is blocked on a job or service, instead of steering it away
	 * from back-to-back waits like a top-level session.
	 */
	tanFork?: boolean;
	/** This session belongs to an advisor: a subagent at the primary's depth, bound by subagent-only settings. */
	advisor?: boolean;
	/** Get this agent's eval executor session ID; keys its retained JS/Python/Ruby/Julia state. */
	getEvalSessionId?: () => string | null;
	/** Get session file */
	getSessionFile: () => string | null;
	/**
	 * Owning journal; full SDK managers also supply registered identity and the
	 * cost ledger (`appendModelUsage`) without changing advisor-local IDs.
	 */
	sessionManager?: Pick<SessionManager, "appendCustomEntry" | "ensureOnDisk" | "flush" | "getBranch" | "getEntries"> &
		Partial<
			Pick<
				SessionManager,
				| "getSessionId"
				| "getLeafId"
				| "appendModelUsage"
				| "getArtifactsDir"
				| "getSessionStorageDirs"
				| "branchNavigationRevision"
			>
		>;
	/**
	 * Set by internal helpers.
	 */
	getEvalKernelOwnerId?: () => string | null;
	/** Get tool-state session ID. */
	getSessionId?: () => string | null;
	/** Id of the main session a session's spawns join when it holds one other than its own (see `spawnRootSessionId`). */
	getRootSessionId?: () => string | undefined;
	/** Agent identity used for IRC routing. Returns the registry id (e.g. "Main", "AuthLoader"). */
	getAgentId?: () => string | null;
	/** Owning session identity for operations that change a live agent's state. */
	getAgentSession?: () => AgentSessionHandle | undefined;
	/** Parent cache identity for sibling sharing; the child stores it independently of its initial model, and each request consumes it only when its own model opts in. */
	getPromptCacheKey?: () => string | undefined;
	/** Prompt cache entry the session's latest main-loop request wrote, while still current (see `AgentSession.promptCacheEntry`). */
	getPromptCacheEntry?: () => PromptCacheEntry | undefined;
	/** Whether something besides the current turn starts this agent's next one (see `AgentSession.hasWakeAfterTurn`). */
	hasWakeAfterTurn?: () => boolean;
	/** Look up a registered tool by name. */
	getToolByName?: (name: string) => AgentTool | undefined;
	/** Look up an enabled tool. */
	getToolForEvalBridge?: (name: string) => AgentTool | undefined;
	/** Current session context for bridged tool execution. */
	getToolContext?: () => AgentToolContext | undefined;
	/** Return whether a built-in tool is active in this turn's tool set. */
	isToolActive?: (name: string) => boolean;
	/** Update the active built-in tool predicate when a session changes tools mid-run. */
	setActiveToolNames?: (names: Iterable<string>) => void;
	/** Canonical map containing every registered tool exactly once. */
	toolRegistry?: Map<string, Tool>;
	/** Tool command presentation state backed by {@link toolRegistry}: which tools run as bash commands. */
	toolCommands?: ToolCommandState;
	/** Agent registry for IRC routing across live sessions. */
	agentRegistry?: AgentRegistryApi;
	/** Idle→parked→revive lifecycle owner; lets explicit cancellation stop a non-job-backed agent registration. Default: AgentLifecycleManager.global(). */
	agentLifecycle?: () => AgentLifecycleApi;
	/** The session directory (`<session>` beside `<session>.jsonl`); `local://` resolves under it. */
	getArtifactsDir?: () => string | null;
	/** Get the ArtifactManager backing this session (shared across parent + subagents). */
	getArtifactManager?: () => ArtifactManagerApi | null;
	/** Claim a spill id and file (`local://<id>.log`) for session-scoped truncated output. */
	allocateOutputArtifact?: () => Promise<{ id?: string; path?: string }>;
	/** Get session spawns */
	getSessionSpawns: () => string | null;
	/** Session-scoped agent definitions (user-tagged model pseudonyms) merged after discovered agents. */
	getSessionAgents?: () => readonly AgentDefinition[];
	/** Explicit grants passed into the child registry, never into its task prompt. */
	getNamedSecrets?: () => readonly NamedSecretEntry[];
	/** Parent's placeholder key location, when separate from the installation default. */
	secretKeyDir?: string;
	/**
	 * Session agents baked into the current base prompt surface. The task
	 * description lists these instead of the live set so tagging a model
	 * mid-session does not mutate the provider tool prefix; the delta rides a
	 * hidden notice. Absent when the embedder has no base-prompt surface.
	 */
	advertisedSessionAgents?: () => readonly AgentDefinition[];
	/**
	 * Per-call model roles baked into the current base prompt surface. The task
	 * and eval descriptions list these instead of live settings so another
	 * instance's role edit does not mutate the provider tool prefix; a real
	 * rebuild absorbs the delta. Absent when the embedder has no surface.
	 */
	advertisedPerCallModel?: () => PerCallModelAdvertisement | undefined;
	/** Get resolved model string if explicitly set for this session */
	getModelString?: () => string | undefined;
	/** Get the current session model string, regardless of how it was chosen */
	getActiveModelString?: () => string | undefined;
	/**
	 * Replace configured secrets in `text` with this session's placeholders before
	 * the tool reports text outside the session.
	 */
	obfuscate?: (text: string) => string;
	/** Get the current session model object (provider/api capabilities), regardless of how it was chosen. */
	getActiveModel?: () => Model | undefined;
	/** Get the session's live per-family service tiers (undefined = none). Source of truth for subagent `tier.subagent: inherit`. */
	getServiceTierByFamily?: () => ServiceTierByFamily | undefined;
	/**
	 * Fires `before_subagent_spawn` on this session's extensions before a child's
	 * model resolves. `signal` cancels awaiting handlers. Undefined when the
	 * session has no extension runner.
	 */
	emitBeforeSubagentSpawn?(
		event: BeforeSubagentSpawnEvent,
		signal?: AbortSignal,
	): Promise<BeforeSubagentSpawnEventResult | undefined>;
	/** Auth storage for passing to subagents (avoids re-discovery) */
	authStorage?: import("../session/auth-storage").AuthStorage;
	/** Model registry for passing to subagents (avoids re-discovery) */
	modelRegistry?: import("../config/model-registry").ModelRegistry;
	/** Agent output manager for unique agent:// IDs across task invocations */
	agentOutputManager?: AgentOutputManager;
	/** Manager of this session's root, shared only with that root's subagents. */
	asyncJobManager?: AsyncJobManagerApi;
	/** MCP manager visible to subagents without relying on the process-global singleton. */
	mcpManager?: MCPManagerApi;
	/** This session's view of {@link mcpManager}; subagents it spawns start from it. Unset for the owner. */
	mcpToolScope?: MCPToolScope;
	/** Brings this session's MCP tools up to its shared manager's current view; set for sessions following a manager they do not own (the owner is refreshed by the manager itself). */
	syncMCPTools?: () => Promise<void>;
	/** Local protocol root to propagate to nested subagents and eval-created agents. */
	localProtocolOptions?: LocalProtocolOptions;
	/** Settings instance for passing to subagents */
	settings: Settings;
	/** Get cumulative session usage statistics (input/output tokens, cost). */
	getUsageStatistics?: () => UsageStatistics;
	/** Bridge to the connected client. */
	getClientBridge?: () => ClientBridge | undefined;
	/** Get cached todo phases for this session. */
	getTodoPhases?: () => TodoPhase[];
	/** Replace cached todo phases for this session. */
	setTodoPhases?: (phases: TodoPhase[]) => void;
	/** Replace the todo list from outside the `todo` tool. */
	commitTodoPhases?: (phases: TodoPhase[]) => void;
	/** Put a `todo` call's change to the selected backend. */
	applyTodoChange?: (
		change: TodoBackendChange,
		commit: () => void,
		signal?: AbortSignal,
	) => TodoApplyOutcome | Promise<TodoApplyOutcome>;
	/** Active workpool items whose incremental yields complete the current turn. */
	getWorkPoolYieldItems?: () => readonly WorkPoolYieldItem[];
	/** The `i` intent the model wrote on a tool call of the current turn, by call ID. */
	getToolCallIntent?: (toolCallId: string) => string | undefined;
	/** Replace the active workpool item contract and refresh its provider-facing prompt. */
	setWorkPoolYieldItems?: (items: readonly WorkPoolYieldItem[]) => Promise<void>;
	/** The tool-choice queue used to force forthcoming tool invocations and carry invocation handlers. */
	getToolChoiceQueue?(): ToolChoiceQueue;
	/** Build a model-provider-specific ToolChoice that targets the named tool, or undefined if unsupported. */
	buildToolChoice?(toolName: string): ToolChoice | undefined;
	/** Steer a hidden custom message into the conversation. */
	steer?(message: { customType: string; content: string; details?: unknown }): void;
	/** Peek the currently in-flight tool-choice queue directive's invocation handler. */
	peekQueueInvoker?(): ((input: unknown) => Promise<unknown> | unknown) | undefined;
	/** Peek the most-recently registered non-forcing pending preview invoker. */
	peekPendingInvoker?(): ((input: unknown) => Promise<unknown> | unknown) | undefined;
	/** Clear stale pending preview markers when a resolution dispatch cannot run them. */
	clearPendingInvokers?(): void;

	/**
	 * What this conversation accumulated through its tools (snapshots, conflict
	 * history, repeat-read counts).
	 */
	state?: ToolConversationState;

	/** Queue a hidden message to be injected at the next agent turn. */
	queueDeferredMessage?(message: CustomMessage): void;
	/**
	 * Opens the channel for the `notify` matches of a background job this session started: each batch
	 * sent through it reaches the session as a notice, delivered like the job's result. Absent where
	 * no session can take the notices; `bash` then refuses `notify`.
	 */
	openAsyncNotify?(job: AsyncNotifySource): (batch: NotifyBatch) => void;
	/**
	 * Queue one batch of `notify` matches from a supervised service this session owns (`entry.owner`),
	 * as it arrives from the daemon. Absent where no session can take the notices; `bash` then
	 * refuses `notify` on a service.
	 */
	queueServiceNotify?(entry: AsyncNotifyEntry): void;
	/** Register cleanup that runs when this session is disposed; returns a handle that removes the cleanup. */
	registerDisposeCallback?(callback: () => void | Promise<void>): (() => void) | void;
	/** Register cleanup that runs when this ToolSession adopts a different session ID. */
	registerSessionChangeCallback?(callback: () => void): (() => void) | void;
	getPlanModeState?: () => { enabled?: boolean; planFilePath?: string } | undefined;
	getPlanReferencePath?: () => string | undefined;
	recordEvalSubagentUsage?: (tokens: number) => void;
	/** Queue late LSP diagnostics (arrived after an edit/write returned) to be shown
	 *  in the transcript and delivered to the model at the next yield, like background
	 *  job results. */
	queueDeferredDiagnostics?(entry: DeferredDiagnosticsEntry): void;
	/** Bump and return the session-global mutation counter for `path`. Edit/write
	 *  tools call this on every file mutation so stale late-diagnostics can be dropped. */
	bumpFileMutationVersion?(path: string): number;
	/** Read the current session-global mutation counter for `path` (0 if never mutated). */
	getFileMutationVersion?(path: string): number;
	/**
	 * Journal a file write made by this agent's edit tools (full contents; `null` = file absent),
	 * so selective commits (`/commit`, the eval `commit` namespace) can attribute its lines.
	 * Never throws.
	 */
	recordFileChange?(change: FileChangeReport): void;
	/** Get the active OpenTelemetry config so subagent dispatch can forward
	 *  the parent's tracer/hooks with the subagent's own identity stamped. */
	getTelemetry?: () => AgentTelemetryConfig | undefined;
	/** Return image attachments visible to tools for resolving labels such as `Image #1`. */
	getImageAttachments?: () => ImageAttachmentEntry[];
}

export type ToolFactory = (session: ToolSession) => Tool | null | Promise<Tool | null>;

/**
 * Public callable factory map. External callers may invoke `BUILTIN_TOOLS.read(session)` or
 * `BUILTIN_TOOLS[name](session)` to construct a tool directly.
 */
export const BUILTIN_TOOLS: Record<BuiltinToolName, ToolFactory> = {
	read: s => new ReadTool(s),
	bash: s => new BashTool(s),
	kernel: s => new KernelTool(s),
	edit: s => new EditTool(s),
	glob: s => new GlobTool(s, { rootPathAlias: true }),
	grep: s => new GrepTool(s),
	task: s => TaskTool.create(s),
	wait: s => new WaitTool(s),
	todo: s => new TodoTool(s),
	web_search: s => new WebSearchTool(s),
	write: s => new WriteTool(s),
};

export const HIDDEN_TOOLS: Record<HiddenToolName, ToolFactory> = {
	yield: s => new YieldTool(s),
};

export type ToolName = BuiltinToolName;

export const SETTINGS_GATED_BUILTIN_TOOL_NAMES: readonly BuiltinToolName[] = Object.keys(
	BUILTIN_TOOLS,
) as BuiltinToolName[];

/** Built-in tool selection {@link createTools} constructs for a session under its current settings. */
export interface BuiltinToolPlan {
	/** Explicit request after auto-includes; undefined selects every allowed built-in. */
	readonly requestedTools: string[] | undefined;
	/** Built-in and hidden tool names to construct, in construction order. */
	readonly names: string[];
	/** Session restriction plus settings gate shared by construction and live reconcile. */
	isAllowed(name: string): boolean;
}

function canUseTaskTool(session: Pick<ToolSession, "settings" | "taskDepth">): boolean {
	return canSpawnAtDepth(cfgTaskMaxRecursionDepth.get(session.settings), session.taskDepth ?? 0);
}

/** Whether startup can begin the agent scan for the requested built-in task tool. */
export function isBuiltinTaskPlanned(
	session: Pick<ToolSession, "settings" | "taskDepth" | "restrictToolNames">,
	toolNames?: readonly string[],
): boolean {
	return (
		canUseTaskTool(session) &&
		(toolNames === undefined
			? session.restrictToolNames !== true
			: toolNames.some(name => normalizeToolName(name) === "task"))
	);
}

/**
 * Resolve which built-in tools `session` gets for `toolNames` under the current
 * settings. Shared by {@link createTools} and the live settings reconcile so both
 * honor explicit lists, `restrictToolNames`, and task depth identically.
 */
export function resolveBuiltinToolPlan(session: ToolSession, toolNames?: string[]): Promise<BuiltinToolPlan> {
	return buildBuiltinToolPlan(session, toolNames);
}

async function buildBuiltinToolPlan(
	session: ToolSession,
	toolNames?: string[],
	_resolveAutoFind?: CreateToolsOptions["resolveAutoFind"],
): Promise<BuiltinToolPlan> {
	const restrictToolNames = session.restrictToolNames === true;
	const includeYield = session.requireYieldTool === true;
	const requestedTools = restrictToolNames
		? normalizeToolNames(toolNames ?? [])
		: toolNames
			? normalizeToolNames(toolNames)
			: undefined;
	const editDisabled = cfgEditMode.get(session.settings) === "none";
	const isToolAllowed = (name: string) => {
		if (name === "edit") return !editDisabled;
		if (name === "bash") return editDisabled || cfgBashEnabled.get(session.settings);
		if (name === "kernel") return cfgKernelEnabled.get(session.settings);
		if (name === "todo")
			return (!includeYield || session.prewalkArmed === true) && cfgTodoEnabled.get(session.settings);
		if (name === "glob") return cfgGlobEnabled.get(session.settings);
		if (name === "grep") return cfgGrepEnabled.get(session.settings);
		if (name === "web_search") return cfgWebSearchEnabled.get(session.settings);
		if (name === "wait") {
			return (
				cfgAsyncEnabled.get(session.settings) ||
				(session.enableIrc !== false && isSessionIrcEnabled(session)) ||
				cfgLaunchEnabled.get(session.settings)
			);
		}
		if (name === "task") return canUseTaskTool(session);
		return true;
	};
	if (includeYield && requestedTools && !requestedTools.includes("yield")) {
		requestedTools.push("yield");
	}
	const names = requestedTools?.filter(
		name => (name in BUILTIN_TOOLS || name in HIDDEN_TOOLS) && isToolAllowed(name),
	) ?? [...Object.keys(BUILTIN_TOOLS).filter(isToolAllowed), ...(includeYield ? ["yield"] : [])];
	return { requestedTools, names, isAllowed: isToolAllowed };
}

/** Allocates tool command presentation state over the session's canonical tool map. */
export function createToolCommandState(
	session: ToolSession,
	tools: Map<string, Tool>,
	builtInNames: Set<string>,
	mountedNames: Set<string> = new Set(),
): ToolCommandState {
	const state: ToolCommandState = {
		tools,
		mountedNames,
		builtInNames,
		isActive: name => session.isToolActive?.(name) === true,
		// Card rendering reads the same predicate as execution: mounted commands
		// plus active top-level tools.
		resolve: name => resolveToolCommand(state, name),
	};
	return state;
}

/** Options for initial built-in tool construction. */
export interface CreateToolsOptions {
	/** Resolve initial `find` in auto mode with the same eligibility as the live native-judge gate. */
	resolveAutoFind?: () => Promise<boolean>;
}

/**
 * Create tools from BUILTIN_TOOLS registry.
 */
export async function createTools(
	session: ToolSession,
	toolNames?: string[],
	options?: CreateToolsOptions,
): Promise<Tool[]> {
	const restrictToolNames = session.restrictToolNames === true;
	const { requestedTools, names } = await buildBuiltinToolPlan(session, toolNames, options?.resolveAutoFind);
	const allTools: Record<string, ToolFactory> = { ...BUILTIN_TOOLS, ...HIDDEN_TOOLS };
	const baseEntries = names.map(name => [name, allTools[name]] as const);

	const activeToolNames = new Set(names);
	if (session.setActiveToolNames) {
		session.setActiveToolNames(activeToolNames);
	} else {
		session.isToolActive = name => activeToolNames.has(name);
	}

	const baseResults = await Promise.all(
		baseEntries.map(async ([name, factory]) => {
			const tool = await logger.time(`createTools:${name}`, factory as ToolFactory, session);
			return tool ? wrapToolWithMetaNotice(tool) : null;
		}),
	);
	let tools = baseResults.filter((r): r is Tool => r !== null);
	const toolRegistry = session.toolRegistry ?? new Map<string, Tool>();
	session.toolRegistry = toolRegistry;
	const builtInNames = new Set(tools.map(tool => tool.name));
	for (const tool of tools) toolRegistry.set(tool.name, tool);

	// Tool commands run inside the `bash` tool. Structured children must expose
	// only their host-provided names, so they never allocate command state that
	// later SDK assembly could populate. Explicitly requested built-ins keep
	// their top-level presentation.
	const toolCommandsEnabled =
		!restrictToolNames && cfgToolsCommands.get(session.settings) && tools.some(tool => tool.name === "bash");
	if (toolCommandsEnabled) {
		const mountBuiltinTools = requestedTools === undefined;
		const mountedNames = new Set<string>();
		const kept: Tool[] = [];
		for (const tool of tools) {
			const mountable = mountBuiltinTools && isMountableAsToolCommand(tool) && tool.name in BUILTIN_TOOLS;
			if (mountable) mountedNames.add(tool.name);
			else kept.push(tool);
		}
		session.toolCommands = createToolCommandState(session, toolRegistry, builtInNames, mountedNames);
		tools = kept;
	}
	if (toolCommandsEnabled) {
		const finalActiveNames = new Set(tools.map(tool => tool.name));
		if (session.setActiveToolNames) session.setActiveToolNames(finalActiveNames);
		else session.isToolActive = name => finalActiveNames.has(name);
	}

	return tools;
}
