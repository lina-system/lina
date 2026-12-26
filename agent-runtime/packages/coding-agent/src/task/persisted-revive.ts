import * as fs from "node:fs/promises";
import * as path from "node:path";
import type { Model } from "@lina-agent-runtime/ai";
import type { AsyncJobManagerApi } from "../async";
import { MAIN_AGENT_RULE_NAME, SUB_AGENT_RULE_NAME } from "../capability/rule";
import type { EffectiveExtensionRoots } from "../capability/types";
import { validateAgentAccountPools } from "../config/account-pools";
import type { ModelRegistry } from "../config/model-registry";
import {
	formatModelStringWithRouting,
	getModelMatchPreferences,
	resolveAgentAdvisorRolePattern,
	resolveExactModelIdentity,
} from "../config/model-resolver";
import { formatModelRoleAlias } from "../config/model-roles";
import type { Settings } from "../config/settings";
import type { PreparedExtension } from "../extensibility/extensions/types";
import { MCPManager } from "../mcp/manager";
import type { PersistedSubagentReviverFactory } from "../registry/agent-lifecycle";
import { type AgentRef, AgentRegistry, MAIN_AGENT_ID } from "../registry/agent-registry";
import { createAgentSession } from "../sdk";
import type { AgentSession } from "../session/agent-session";
import type { AgentSessionHandle } from "../session/agent-session-handle";
import type { ArtifactManagerApi } from "../session/artifacts";
import type { AuthStorage } from "../session/auth-storage";
import type { CostGateApi } from "../session/cost-gate";
import { installRetryFallbackRole } from "../session/retry-fallback-chains";
import type { PersistedSessionInit } from "../session/session-entries";
import { extractSessionInit, hasConversationalHistory, SessionManager } from "../session/session-manager";
import { assertModelFitsTaskEffortCeiling } from "../thinking/levels";
import type { EventBus } from "../utils/event-bus";
import { isCompletionProbeEnabled } from "./completion-probe";
import { discoverAgents, getAgent } from "./discovery";
import {
	compactionThresholdSettings,
	createSubagentSettings,
	followMCPTools,
	recordMCPToolGrants,
	softRequestBudgetFor,
	subagentRetryFallbackRole,
	usesYield,
	wireRevivedSubagentSession,
} from "./executor";
import {
	assertPerCallModelApproved,
	parentModelGrantPattern,
	PerCallModelError,
	type PerCallModelGrants,
	PerCallModelUnavailableError,
} from "./model-approval";
import { cfgTaskAgentAccountPools, taskEffortCeiling } from "./settings";
import type { AgentDefinition } from "./types";

/**
 * Ambient context the reviver needs at revive time. The top-level session is
 * kept LIVE (cwd / artifact manager read on demand) so a later `/new` or cwd
 * move is followed rather than snapshotted; auth/models/settings are
 * process-stable and captured by reference.
 */
export interface PersistedSubagentReviveContext {
	session: AgentSession;
	authStorage: AuthStorage;
	modelRegistry: ModelRegistry;
	settings: Settings;
	/** LSP policy of the top-level session; revived subagents inherit it rather than defaulting on. */
	enableLsp: boolean;
	/**
	 * Shared event bus feeding RPC/collab subagent subscriptions. Passed through
	 * to the wake-turn monitor so an IRC send to a cold-revived subagent emits
	 * the same lifecycle/progress frames a live run does.
	 */
	eventBus?: EventBus;
	/** Root-scoped observability bus the revived run's frames also publish to. */
	subagentEventBus?: EventBus;
}

/**
 * Everything one cold revive of a persisted subagent needs, built on main per revive and
 * cloneable (live objects cross as their bridged proxies), so the session can be created
 * on main or inside a pooled worker alike.
 */
export interface PersistedReviveSpec {
	readonly id: string;
	readonly displayName: string;
	readonly parentId: string | undefined;
	readonly sessionFile: string;
	/** Depth derived from the persisted parent chain (drives capability gating). */
	readonly taskDepth: number;
	/** The live top-level session revived agents join (cwd, extension roots, parent grants). */
	readonly root: AgentSessionHandle;
	/** Registry id of {@link root}. */
	readonly rootAgentId: string;
	/**
	 * {@link root}'s live extension-root policy, which revived agents inherit: a main-thread
	 * function a worker calls synchronously, and the mirror of a worker-homed revival evaluates on main.
	 */
	readonly extensionRoots: () => EffectiveExtensionRoots;
	/**
	 * Id of the main session whose subagent tree the revived agent and its spawns join: the one its record names
	 * (a restored agent's, or one spawned before a `/new`), else {@link root}'s.
	 */
	readonly rootSessionId: string;
	readonly costGate: CostGateApi;
	readonly asyncJobManager: AsyncJobManagerApi | undefined;
	/** The root's artifact manager at revive time; a revived agent adopts it. */
	readonly artifactManager: ArtifactManagerApi | undefined;
	readonly preparedExtensions: readonly PreparedExtension[] | undefined;
	/** {@link root}'s `allowRestrictedExtensionTools` policy, applied when the revived contract is restricted. */
	readonly allowRestrictedExtensionTools: boolean;
	readonly authStorage: AuthStorage;
	readonly modelRegistry: ModelRegistry;
	readonly settings: Settings;
	readonly enableLsp: boolean;
	readonly eventBus: EventBus | undefined;
	readonly subagentEventBus: EventBus | undefined;
}

/** Durable agent definition name, rejecting legacy `main`/`sub` sentinel values. */
export function persistedAgentName(displayName: string, init: PersistedSessionInit): string {
	const normalized = init.agent?.trim().toLowerCase();
	return init.agent && normalized !== MAIN_AGENT_RULE_NAME && normalized !== SUB_AGENT_RULE_NAME
		? init.agent
		: displayName;
}

/**
 * The agent definition a cold-revived subagent's monitored turns report (IRC wakes,
 * `omp --restore`): persisted files predate an agent-source field, so frames carry
 * the runtime-neutral `user` source; the name is the registry ref's.
 */
export function persistedAgentDefinition(displayName: string, init: PersistedSessionInit): AgentDefinition {
	return { name: displayName, description: "", systemPrompt: init.systemPrompt.join("\n\n"), source: "user" };
}

/**
 * Build the factory the {@link AgentLifecycleManager} uses to cold-revive a
 * `parked` subagent ref restored from disk (Agent Hub scan, collab mirror, or a
 * resumed process). Such a ref carries a sessionFile but no in-memory adoption —
 * the executor's live reviver closure died with the process/turn that spawned
 * it — so `ensureLive` (IRC sends, hub focus) would otherwise refuse it.
 *
 * This rebuilds the subagent the same way `--resume` rebuilds a session: reopen
 * the JSONL and replay it through {@link createAgentSession}. The catch is that
 * resume restores only conversation/model from the file — the runtime contract
 * (tools / system prompt / output schema / kind) is built from options, so a
 * bare reopen would resurrect a wrong (top-level) session. We source that
 * contract from the persisted `session_init` entry instead, and mirror the
 * executor's subagent wiring (MCP proxy tools, depth-derived gating,
 * yield-required, active-tool clamp, registry status sync).
 */
export function createPersistedSubagentReviverFactory(
	ctx: PersistedSubagentReviveContext,
): PersistedSubagentReviverFactory {
	const registry = AgentRegistry.global();
	return async ref => {
		const sessionFile = ref.sessionFile;
		if (!sessionFile) return undefined;
		const peek = await SessionManager.peekSessionInit(sessionFile);
		// No persisted contract (pre-session_init file) or the recorded workspace
		// is gone (isolated/merged worktree, moved dir): leave it transcript-only
		// (history://) rather than resurrect a wrong or broken session.
		if (!peek?.init) return undefined;
		// Gate on the stamped contract so a retained isolated workspace never revives in parent cwd.
		if (peek.init.isolated) return { refused: "it ran isolated, and isolated runs are not resumable by design" };
		try {
			await fs.stat(peek.cwd);
		} catch {
			return undefined;
		}
		// taskDepth drives real capability gating (task-spawn allowance, memory
		// startup, …); derive it from the persisted parent chain rather than
		// assuming a fixed level.
		let taskDepth = 1;
		let parentId = ref.parentId;
		const seen = new Set<string>();
		while (parentId && parentId !== MAIN_AGENT_ID && !seen.has(parentId)) {
			seen.add(parentId);
			taskDepth++;
			parentId = registry.get(parentId)?.parentId;
		}
		return async expectedRef => {
			// Live root state is read per revive, so a later `/new` or cwd move is followed.
			const root = ctx.session;
			return revivePersistedSubagent(
				{
					id: ref.id,
					displayName: ref.displayName,
					parentId: ref.parentId,
					sessionFile,
					taskDepth,
					root,
					rootAgentId: root.getAgentId?.() ?? MAIN_AGENT_ID,
					extensionRoots: () => root.effectiveExtensionRoots,
					rootSessionId: expectedRef.history?.rootSessionId ?? root.sessionManager.getSessionId(),
					costGate: root.costGate,
					asyncJobManager: root.asyncJobManager,
					artifactManager: root.sessionManager.getArtifactManager() ?? undefined,
					preparedExtensions: root.preparedExtensions,
					allowRestrictedExtensionTools: root.allowRestrictedExtensionTools,
					authStorage: ctx.authStorage,
					modelRegistry: ctx.modelRegistry,
					settings: ctx.settings,
					enableLsp: ctx.enableLsp,
					eventBus: ctx.eventBus,
					subagentEventBus: ctx.subagentEventBus,
				},
				expectedRef,
			);
		};
	};
}

/**
 * Rebuild the persisted subagent of `spec` on the calling thread (main, or the pooled
 * worker that will home it) and claim `expectedRef` for it.
 */
export async function revivePersistedSubagent(spec: PersistedReviveSpec, expectedRef: AgentRef): Promise<AgentSession> {
	const ref = { id: spec.id, displayName: spec.displayName, parentId: spec.parentId };
	const { sessionFile, taskDepth } = spec;
	// Re-open fresh on every revive: park closes the writer, so this takes
	// the single-writer lock cleanly and restores the full message history.
	const reopened = await SessionManager.open(sessionFile, undefined, undefined, {
		suppressBreadcrumb: true,
		throwIfMissing: true,
	});
	const entries = reopened.getEntries();
	const init = extractSessionInit(entries);
	if (!init || !hasConversationalHistory(entries)) {
		await reopened.close();
		throw new Error(
			init
				? `Cannot revive subagent "${ref.id}": session file "${sessionFile}" has no message history (truncated to header/session_init). The agent was not revived.`
				: `Cannot revive subagent "${ref.id}": session file "${sessionFile}" has no persisted session contract. The agent was not revived.`,
		);
	}
	const resolveParentSession = () =>
		ref.parentId === spec.rootAgentId ? spec.root : AgentRegistry.global().get(ref.parentId ?? "")?.session;
	let perCallModel: Model | undefined;
	let assertApprovedModel: ((model: Model) => void) | undefined;
	if (init.perCallModel) {
		try {
			if (!init.perCallModelIdentity || init.perCallThinkingLevel === undefined) {
				throw new PerCallModelError(
					`Cannot revive subagent "${ref.id}": its per-call model identity and thinking level were not recorded separately, so they cannot be restored exactly. The agent was not revived.`,
				);
			}
			await spec.modelRegistry.awaitBackgroundRefresh();
			perCallModel = resolveExactModelIdentity(init.perCallModelIdentity, spec.modelRegistry);
			if (!perCallModel) {
				throw new PerCallModelError(
					`Cannot revive subagent "${ref.id}": its per-call model ${init.perCallModelIdentity} is no longer available. A per-call worker revives only on its exact saved model.`,
				);
			}
			const parentSession = resolveParentSession();
			// File definitions follow the live parent's discovery scope; a missing parent
			// can use current root file discovery, never unrelated root-local pseudonyms.
			const discoverySession = parentSession ?? spec.root;
			const configuredAgent = init.agent
				? getAgent(
						[
							...(
								await discoverAgents(
									discoverySession.sessionManager.getCwd(),
									undefined,
									discoverySession.effectiveExtensionRoots,
								)
							).agents,
							...(parentSession?.getSessionAgents() ?? []),
						],
						init.agent,
					)
				: undefined;
			const matchPreferences = structuredClone(getModelMatchPreferences(spec.settings.grantAuthority()));
			const grantsByParent = new Map<string | undefined, PerCallModelGrants>();
			assertApprovedModel = model => {
				const liveParent = resolveParentSession();
				const parentModelPattern = liveParent?.model ? parentModelGrantPattern(liveParent.model) : undefined;
				let grants = grantsByParent.get(parentModelPattern);
				if (!grants) {
					grants = {
						settings: spec.settings,
						agentName: init.agent ?? ref.displayName,
						agentModel: configuredAgent?.model,
						agentSource: configuredAgent?.source,
						agentRemoved: configuredAgent === undefined,
						parentModelPattern,
						matchPreferences,
					};
					grantsByParent.set(parentModelPattern, grants);
				}
				try {
					assertPerCallModelApproved(model, grants, spec.modelRegistry);
				} catch (error) {
					if (liveParent || !(error instanceof PerCallModelError) || error instanceof PerCallModelUnavailableError)
						throw error;
					throw new PerCallModelError(
						`${error.message} Parent agent "${ref.parentId ?? "unknown"}" of revived subagent "${ref.id}" is not live; its model grants nothing and its parent-local agent grants are unavailable until the parent is revived.`,
					);
				}
			};
			assertApprovedModel(perCallModel);
			assertModelFitsTaskEffortCeiling(perCallModel, taskEffortCeiling(spec.settings));
		} catch (error) {
			await reopened.close();
			throw error;
		}
	}

	// Rebuild the same advisor opt-in the original spawn resolved: `"on"` =
	// advisor-role model, anything else = the pattern stamped onto this
	// session's `modelRoles.advisor`. Spawn persists it already expanded
	// against the spawning owner's roles (a parent subagent may override
	// them); expanding again is a no-op for those and only resolves aliases
	// in files written before that. Absent = unadvised (the
	// createSubagentSettings default).
	const subagentSettings = createSubagentSettings(spec.settings, {
		...(init.readSummarize === false && { "read.summarize.enabled": false }),
		...(init.advisor &&
			init.advisor !== "on" && {
				modelRoles: {
					...spec.settings.getModelRoles(),
					advisor: resolveAgentAdvisorRolePattern(init.advisor, spec.settings),
				},
			}),
		...compactionThresholdSettings(init.compactionThreshold),
	});
	if (init.retryFallback)
		installRetryFallbackRole(subagentSettings, subagentRetryFallbackRole(ref.id), init.retryFallback);
	const rawPools = cfgTaskAgentAccountPools.get(spec.settings);
	const agentAccountPools = Object.keys(rawPools).length > 0 ? validateAgentAccountPools(rawPools) : {};
	const spawnModelPattern =
		init.modelRole && init.modelRole !== "default"
			? [formatModelRoleAlias(init.modelRole), ...(init.resolvedModel ? [init.resolvedModel] : [])]
			: init.resolvedModel;
	// A session-local switch since spawn (a prewalk handoff) is the model the agent
	// was working on; the spawn selection only backs it up when it is unavailable.
	const sessionLocalModel = reopened.getSessionLocalModelChange()?.model;
	// A per-call worker revives only onto its exact saved model: no role alias, no auth fallback.
	const persistedModelPattern = init.perCallModel
		? undefined
		: sessionLocalModel
			? [sessionLocalModel, ...(spawnModelPattern === undefined ? [] : [spawnModelPattern].flat())]
			: spawnModelPattern;
	if (spec.artifactManager) reopened.adoptArtifactManager(spec.artifactManager);
	// A restricted persisted contract must not consult process-global MCP
	// state: same-name MCP tools are untrusted capability sources.
	const restrictToolNames = init.restrictToolNames === true;
	const mcpManager = restrictToolNames ? undefined : MCPManager.instance();
	// Subscribe before minting proxies so a manager change during startup is replayed on bind.
	// The revived session reopens its own view from the grants its record kept. A record restored from
	// its transcript has none, so that view opens from the owner's, as in a new process.
	const mcpFollower = mcpManager
		? followMCPTools(mcpManager, {
				scope: reopened.getSessionId(),
				grants: expectedRef.history?.mcpToolGrants,
				onClose: recordMCPToolGrants(ref.id),
			})
		: undefined;
	const mcpProxyTools = mcpFollower?.proxyTools() ?? [];

	let session: AgentSession;
	try {
		({ session } = await createAgentSession({
			cwd: spec.root.sessionManager.getCwd(),
			costGate: spec.costGate,
			authStorage: spec.authStorage,
			subagentEventBus: spec.subagentEventBus,
			modelRegistry: spec.modelRegistry,
			...(perCallModel && { model: perCallModel, thinkingLevel: init.perCallThinkingLevel ?? undefined }),
			...(persistedModelPattern && { modelPattern: persistedModelPattern }),
			modelPatternParentFallback: init.perCallModel ? undefined : init.resolvedModel,
			settings: subagentSettings,
			sessionManager: reopened,
			agentId: ref.id,
			agentDisplayName: ref.displayName,
			// `agents` rule scoping keys on the durable definition name (see `persistedAgentName`).
			agentName: persistedAgentName(ref.displayName, init),
			parentTaskPrefix: ref.id,
			asyncJobManager: spec.asyncJobManager,
			parentAgentId: ref.parentId,
			rootSessionId: spec.rootSessionId,
			oauthAccountPools:
				init.agent && Object.hasOwn(agentAccountPools, init.agent) ? agentAccountPools[init.agent] : undefined,
			...(assertApprovedModel && {
				thinkingLevelCeiling: taskEffortCeiling(spec.settings),
				disableModelFallback: true,
				disableServerSideFallback: true,
				assertDispatchModel: (model: Model) => {
					assertApprovedModel(model);
					assertModelFitsTaskEffortCeiling(model, taskEffortCeiling(spec.settings));
				},
			}),
			expectedAgentRef: expectedRef,
			taskDepth,
			// Same cap as a fresh spawn: bridge long tool waits, never warm after the subagent settles.
			cacheWarming: "streaming",
			toolNames: init.tools,
			// The persisted enabled set includes tool commands: keep them as commands,
			// or they come back as top-level tools and change the replayed tool list.
			mountedToolNames: init.mountedTools,
			outputSchema: init.outputSchema,
			outputSchemaMode: init.outputSchemaMode,
			restrictToolNames: restrictToolNames || undefined,
			allowRestrictedExtensionTools: spec.allowRestrictedExtensionTools,
			requireYieldTool: usesYield(init.outputSchema),
			systemPrompt: () => [...init.systemPrompt],
			// Inherit current owner policy, never extension authority from a transcript.
			extensionRoots: spec.extensionRoots,
			preloadedPreparedExtensions: spec.preparedExtensions,
			// Legacy files omit `spawns`; fail closed instead of defaulting to wildcard.
			spawns: init.spawns ?? "",
			hasUI: false,
			enableLsp: restrictToolNames ? false : spec.enableLsp,
			...(restrictToolNames
				? { enableIrc: false, enableMCP: false, preloadedExtensionPaths: [], preloadedCustomToolPaths: [] }
				: {
						enableMCP: !mcpManager,
						mcpManager,
						mcpTools: mcpProxyTools.length > 0 ? mcpProxyTools : undefined,
						mcpToolScope: mcpFollower?.scope,
						syncMCPTools: mcpFollower ? () => mcpFollower.sync() : undefined,
					}),
		}));
	} catch (error) {
		mcpFollower?.dispose();
		throw error;
	}
	if (init.perCallModel) {
		try {
			const saved = init.perCallModelIdentity!;
			const identity = session.model ? formatModelStringWithRouting(session.model) : undefined;
			if (identity !== saved) {
				throw new PerCallModelError(
					`Cannot revive subagent "${ref.id}": its per-call model ${saved} is no longer available${identity ? ` (resolution found ${identity})` : ""}. A per-call worker revives only on its exact saved model.`,
				);
			}
			// An explicit unset selector must not inherit a new default while reviving.
			if (init.perCallThinkingLevel === null) session.setThinkingLevel(undefined);
		} catch (error) {
			mcpFollower?.dispose();
			await session.dispose();
			throw error;
		}
	}
	mcpFollower?.bind(session);
	// Clamp the active set to the persisted list: createAgentSession's
	// `alwaysInclude` can re-add non-defaultInactive extension/custom tools
	// the original run didn't carry. Unknown/missing names are ignored.
	await session.setActiveToolsByName([...init.tools, ...session.getMountedToolCommandNames()]);
	// The yield tool's schema carries the last batch's items; the replayed prefix must match it.
	if (init.workPoolYieldItems) await session.setWorkPoolYieldItems(init.workPoolYieldItems);
	await wireRevivedSubagentSession(session, {
		id: ref.id,
		wake: {
			id: ref.id,
			agent: persistedAgentDefinition(ref.displayName, init),
			completionProbe: isCompletionProbeEnabled(spec.settings, taskDepth - 1),
			...softRequestBudgetFor(persistedAgentName(ref.displayName, init), spec.settings),
			eventBus: spec.eventBus,
			subagentEventBus: spec.subagentEventBus,
			sessionFile,
			outputSchema: init.outputSchema,
			outputSchemaMode: init.outputSchemaMode,
			// Anchor artifacts to the revived ref's own dir (its parent's children
			// dir), not the live root session's, matching the spawn callers (#11563).
			artifactsDir: path.dirname(sessionFile),
		},
	});
	return session;
}
