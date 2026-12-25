/** One session driven by wire frames (docs/core/engine.md). */
import * as path from "node:path";
import { type AgentToolResult, ThinkingLevel } from "@lina-agent-runtime/agent-core";
import {
	type Api,
	type AssistantMessage,
	type AssistantMessageEvent,
	AuthStorage,
	type Context,
	type Model,
	type PriorRequest,
	REQUEST_ID_HEADER,
	type StreamOptions,
} from "@lina-agent-runtime/ai";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import { sendsImageInputOnWire } from "@lina-agent-runtime/ai/providers/vision-guard";
import { extractRetryHint, logger, prompt } from "@lina-agent-runtime/utils";
import { ModelRegistry } from "../packages/coding-agent/src/config/model-registry";
import { setCommandConfigValuesEnabled } from "../packages/coding-agent/src/config/resolve-config-value";
import { Settings } from "../packages/coding-agent/src/config/settings";
import { heldShellProcesses, setCommandRunGuard } from "../packages/coding-agent/src/exec/bash-executor";
import { listLeftoverProcesses } from "../packages/coding-agent/src/exec/session-processes";
import type { MCPManager } from "../packages/coding-agent/src/mcp/manager";
import { createAgentSession, DISKLESS_SESSION_OPTIONS } from "../packages/coding-agent/src/sdk";
import type { AgentSession, AgentSessionEvent } from "../packages/coding-agent/src/session/agent-session";
import {
	createInterruptedToolResults,
	createInterruptedTurnAbortMessage,
} from "../packages/coding-agent/src/session/exit-diagnostics";
import type { ModelUsageRecord } from "../packages/coding-agent/src/session/session-entries";
import { SessionManager } from "../packages/coding-agent/src/session/session-manager";
import { RpcSessionSettleWatcher } from "../packages/coding-agent/src/session/session-settle";
import { cfgImagesBlockImages } from "../packages/coding-agent/src/session/settings";
import { loadBundledAgents } from "../packages/coding-agent/src/task/agents";
import { cfgTaskMaxRuntimeMs } from "../packages/coding-agent/src/task/settings";
import {
	TASK_SUBAGENT_EVENT_CHANNEL,
	TASK_SUBAGENT_LIFECYCLE_CHANNEL,
	type HostedSubagents,
	type SubagentEventPayload,
	type SubagentLifecyclePayload,
} from "../packages/coding-agent/src/task/types";
import { setHostCommandEnv } from "../packages/coding-agent/src/tools/bash";
import { kReadOriginals, type ReadOriginal, type WithReadOriginals } from "../packages/coding-agent/src/tools/details/read-originals";
import { setReadPathVariantsEnabled } from "../packages/coding-agent/src/tools/path-utils";
import type { BackgroundDelivery } from "../packages/coding-agent/src/tools/registry";
import { setUnpackedAsarMembersEnabled } from "../packages/utils/src/ar/asar";
import { setSearchGate } from "../packages/coding-agent/src/tools/search-gate";
import { EventBus } from "../packages/coding-agent/src/utils/event-bus";
import { recordedKind } from "./failure";
import {
	type BackgroundItem,
	type CoreFrame,
	type DetachAcceptedFrame,
	type Effort,
	type Ending,
	type EngineFrame,
	FrameError,
	type MaskedFrame,
	nonNegativeMs,
	type OpenFrame,
	type ReadFrame,
	retryAfterMs,
	type RetryFrame,
	type SayFrame,
	sendFrame,
	type SettledError,
	type ToolResultFrame,
	type VerdictFrame,
} from "./frames";
import {
	createAskExtension,
	createCompactionGateExtension,
	createDepthExtension,
	createHostTools,
	createMaskExtension,
	createScratchNoteExtension,
	createSearchGate,
	createToolLimitExtension,
	createTurnBudgetExtension,
	keepMasked,
	maskText,
	NOT_MASKED,
	Replies,
} from "./host-tools";
import type { McpOriginal, WithMcpOriginal } from "./mcp";
import { Parts } from "./parts";
import { ReportCards } from "./report-card";
import { toolCatalog } from "./tool-search";
import { resultBound } from "./result-bound";
import { FrameSessionStorage } from "./session-lines";
import { SessionFolderGuard } from "./session-guard";
import backgroundResultTemplate from "./background-result.md" with { type: "text" };
import subagentBlock from "./subagent-block.md" with { type: "text" };
import { SubagentGate } from "./subagents";

const SECRET_MASK = "«redacted-secret»";
const WHOLE_LIMIT = 8 * 1024 * 1024;
const NO_HANDLER_TIMEOUT_MS = 2 ** 31 - 1;
const THINKING: Record<Effort, ThinkingLevel> = {
	none: ThinkingLevel.Off,
	minimal: ThinkingLevel.Minimal,
	low: ThinkingLevel.Low,
	medium: ThinkingLevel.Medium,
	high: ThinkingLevel.High,
	xhigh: ThinkingLevel.XHigh,
	max: ThinkingLevel.Max,
};
type FollowingFrame = Exclude<CoreFrame, { type: "open" | "line" }>;
type Turn =
	| { phase: "idle" }
	| { phase: "running"; id: number; pending: SayFrame[]; hold?: "armed" | "reached" | "sent"; capped?: true }
	| { phase: "stopping"; id: number; held: Array<SayFrame | RetryFrame> };

/** A model id as the core keeps it (`serve/node/usage.rs`). */
const MODEL_ID = /^[A-Za-z0-9._:/@+-]{1,128}$/;

/** Who in the run made a request, as the core's relay keeps it beside the request's id. */
const REQUEST_BY_HEADER = "x-lina-request-by";
const requestBy = (options: StreamOptions, lead: string | undefined): "run" | "subagent" | "summary" =>
	options.initiatorOverride === "agent"
		? "summary"
		: options.sessionId === undefined || options.sessionId === lead
			? "run"
			: "subagent";

type UsageMarks = { subagent: true; selection: string; reasoning_effort?: string } | { compaction: true };
/** `own`: the session's own work brought it, not a `background_result` frame. */
type CoreBackgroundEntry = BackgroundItem & { deliveredAt?: number; own?: BackgroundDelivery };
const CORE_BACKGROUND_MESSAGE_TYPE = "core-background-result";
/** How long the next model request waits for the core to persist and revalidate a gated tool result. */
const RESULT_GATE_WAIT_MS = 60_000;

export class Engine {
	readonly #session: AgentSession;
	readonly #results: Replies<ToolResultFrame>;
	readonly #verdicts: Replies<VerdictFrame>;
	readonly #masks: Replies<MaskedFrame>;
	readonly #detaches: Replies<DetachAcceptedFrame>;
	readonly #gatedResults = new Map<string, PromiseWithResolvers<boolean>>();
	readonly #queuedBackgroundIds = new Set<string>();
	readonly #deliveredBackgroundIds = new Set<string>();
	readonly #settle: RpcSessionSettleWatcher;
	readonly #send: (frame: EngineFrame) => void;
	#mcp:
		| {
				manager: MCPManager;
				end: (manager: MCPManager) => Promise<void>;
				readOriginal: (details: unknown) => McpOriginal | undefined;
		  }
		| undefined;
	#turn: Turn = { phase: "idle" };
	#turnCount = 0;
	#agentStarted = false;
	#says = 0;
	#rounds = 0;
	readonly #roundLimit: number | undefined;
	#queuing = new Set<Promise<void>>();
	// Subagent id to the id of the `task` call that started it: the call whose tool row a subagent's reads are kept under.
	#subagentCalls = new Map<string, string>();
	readonly #subagents: SubagentGate;
	#parts: Parts | undefined;
	#guard: SessionFolderGuard | undefined;
	#failure: SettledError | undefined;
	#lastAnswer: AssistantMessage | undefined;
	#streaming: { answer: number; textParts: number; firstTokenMs?: number } | undefined;
	readonly #cards: ReportCards | undefined;

	constructor(
		session: AgentSession,
		results: Replies<ToolResultFrame>,
		verdicts: Replies<VerdictFrame>,
		masks: Replies<MaskedFrame>,
		subagents: SubagentGate,
		send: (frame: EngineFrame) => void = sendFrame,
		reportTool = false,
		roundLimit?: number,
		detaches: Replies<DetachAcceptedFrame> = new Replies<DetachAcceptedFrame>("d"),
	) {
		this.#cards = reportTool ? new ReportCards(send) : undefined;
		this.#session = session;
		this.#results = results;
		this.#verdicts = verdicts;
		this.#masks = masks;
		this.#detaches = detaches;
		this.#subagents = subagents;
		this.#send = send;
		this.#roundLimit = roundLimit;
		this.#settle = new RpcSessionSettleWatcher(
			session,
			() => this.#agentSettled(),
			() => this.#queuing.size > 0,
		);
		session.subscribe(event => this.#onEvent(event));
		// Installed upfront so no timeout bypasses hold; a hold reaches the subagents through their own gate (SubagentGate).
		session.agent.addBeforeModelCall((_ctx, signal) => this.#gate(signal));
	}

	static async start(open: OpenFrame, agentDir: string, stored: readonly string[]): Promise<Engine> {
		setCommandConfigValuesEnabled(false);
		setReadPathVariantsEnabled(false);
		setUnpackedAsarMembersEnabled(false);
		const index = open.models.findIndex(spec => spec.id === open.model);
		const worker = open.tools.some(tool => tool.name === "lina_recall");
		const bundledAgents = loadBundledAgents();
		if (worker) {
			const clash = open.agents.find(agent => bundledAgents.some(other => other.name === agent.name));
			if (clash) throw new FrameError("malformed", `A bundled agent already uses the name "${clash.name}".`);
		}
		const selector = (id: string, effort = open.effort) =>
			`lina-${open.models.findIndex(spec => spec.id === id)}/${id}:${THINKING[effort]}`;
		const routes = new Map(open.agents.flatMap(agent => (agent.route ? [[agent.name, agent.route] as const] : [])));
		const settings = Settings.isolated({
			"edit.modelVariants": open.edit,
			"extensionHandlers.toolCallTimeoutMs": NO_HANDLER_TIMEOUT_MS,
			"retry.enabled": false,
			"retry.maxHttpAttempts": 1,
			"launch.enabled": false,
			"task.workerThreads": 0,
			"task.isolation.enabled": false,
			"read.recoverMissingPath": false,
			"async.enabled": open.async_jobs,
			// Shell auto-backgrounding stays off until shell jobs have durable ownership beyond the turn's engine process.
			"bash.autoBackground.enabled": false,
			"bash.remindBackground": false,
			"kernel.enabled": open.code_kernel !== undefined,
			...(open.code_kernel && {
				"kernel.memoryMb": open.code_kernel.memory_mib,
				"kernel.cpuSeconds": open.code_kernel.cpu_seconds,
				"kernel.detachAfterMs": open.code_kernel.detach_ms,
			}),
			"bash.reapOrphans": open.takes_over !== true,
			"compaction.enabled": open.compaction,
			// One method, whose every request `#summarized` reports, and no summary made ahead of time, so a held turn has none in flight.
			...(open.compaction && { "compaction.methodOrder": ["soft"], "compaction.asyncEnabled": false }),
			"compaction.supersedeReads": false,
			"compaction.dropUseless": false,
			"model.loopGuard.enabled": false,
			// The core counts every call of a turn by itself (docs/core/engine.md); two guards would end a turn at two counts.
			"model.toolCallLoopGuard.enabled": false,
			"images.describeForTextModels": false,
			"magicKeywords.enabled": false,
			"todo.reminders": false,
			// A spilled view (10 KB of head and of tail) and a read page, which stops at the threshold, stay under the result bound.
			"tools.artifactSpillThreshold": 24,
			"tools.artifactHeadBytes": 10,
			"tools.artifactTailBytes": 10,
			"task.agentModelOverrides": Object.fromEntries(
				[...bundledAgents, ...open.agents].map(agent => [
					agent.name,
					`lina-${index}/${open.model}:${THINKING[open.effort]}`,
				]),
			),
			"task.maxConcurrency": open.subagents.at_once,
			// One past the core's depth: a subagent at that depth keeps `task`, so its tools are its parent's; createDepthExtension refuses the call.
			"task.maxRecursionDepth": open.subagents.depth + 1,
			"worktree.clone": false,
			"mcp.shared": false,
			"tools.commands": false,
		});
		// Headless sessions register every model at runtime and store no provider tokens.
		const authStorage = await AuthStorage.create(":memory:");
		const modelRegistry = new ModelRegistry(authStorage, path.join(agentDir, "models.yml"), {
			ignoreLocalModelConfig: true,
			settings,
			cacheDbPath: ":memory:",
		});
		open.models.forEach((spec, i) => {
			const provider = `lina-${i}`,
				apiKey = spec.api_key ?? "N/A";
			authStorage.keys.setRuntime(provider, apiKey);
			modelRegistry.registerProvider(provider, {
				baseUrl: spec.base_url,
				apiKey,
				api: spec.api as Api,
				headers: { "session-id": open.session, ...(open.request_ids && { [REQUEST_ID_HEADER]: "each" }) },
				models: [
					{
						id: spec.id,
						name: spec.id,
						reasoning: spec.reasoning,
						input: spec.images ? ["text", "image"] : ["text"],
						cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
						contextWindow: spec.context_window,
						maxTokens: spec.max_output,
					},
				],
				...(open.request_ids && {
					stream: (model: Model<Api>, context: Context, options: StreamOptions) =>
						streamOpenAICompletions(model as Model<"openai-completions">, context, {
							...options,
							headers: { ...options.headers, [REQUEST_BY_HEADER]: requestBy(options, session.agent.sessionId) },
						}),
				}),
			});
		});
		const model = index < 0 ? undefined : modelRegistry.find(`lina-${index}`, open.model);
		if (!model) throw new FrameError("failed", `open.model "${open.model}" is not in open.models`);

		const [results, verdicts, masks, detaches] = [
			new Replies<ToolResultFrame>("c"),
			new Replies<VerdictFrame>("a"),
			new Replies<MaskedFrame>("m"),
			new Replies<DetachAcceptedFrame>("d"),
		];
		// The files each search shows, by call, so its result is masked by what they hold.
		const searched = new Map<string, Set<string>>();
		setSearchGate(createSearchGate(verdicts, searched));
		const hostToolNames = new Set(open.tools.map(t => t.name)),
			cwd = process.cwd();
		const storage = new FrameSessionStorage(),
			sessionDir = path.join(agentDir, "sessions");
		// The conversation's own folder, whether this is its first turn or a later one: the saved outputs a turn names stay readable
		// in the turns after it. With no stored lines the file is missing, so `open` starts a new session at that path.
		const file = path.join(sessionDir, `${open.session}.jsonl`);
		if (stored.length > 0) storage.seed(file, stored);
		// Every text the session or its subagents keep in the folder is masked by the core before its first write, or not kept.
		const kept = new Set<string>();
		const guard = new SessionFolderGuard(path.join(sessionDir, open.session));
		const sessionManager = await SessionManager.open(file, sessionDir, storage, {
			initialCwd: cwd,
			suppressBreadcrumb: true,
			keepText: keepMasked(masks, kept),
			writeLock: fn => guard.withWrite(fn),
		});
		if (stored.length > 0) {
			if (open.worker_activity) sessionManager.setCwdWithoutRelocation(cwd);
			const branch = sessionManager.getBranchView();
			const abort = createInterruptedTurnAbortMessage(
				branch,
				{ api: model.api, provider: model.provider, model: model.id },
				{ assumeExit: true },
			);
			if (abort) {
				for (const r of createInterruptedToolResults(branch)) sessionManager.appendMessage(r);
				sessionManager.appendMessage(abort);
			}
		} else await sessionManager.ensureOnDisk();
		setHostCommandEnv(open.env, SECRET_MASK);
		setCommandRunGuard(signal => guard.enterCommand(signal));
		let mcp: Engine["#mcp"];
		if (open.mcp_servers.length > 0) {
			const mcpMod = await import("./mcp");
			const manager = await mcpMod.connectMcp(open.mcp_servers, cwd, sendFrame);
			const originalKey = mcpMod.kMcpOriginal;
			mcp = {
				manager,
				end: mcpMod.endMcp,
				readOriginal: details => {
					const rec = details as WithMcpOriginal | undefined;
					const original = rec?.[originalKey];
					if (original) delete rec[originalKey];
					return original;
				},
			};
		}
		let session: AgentSession;
		const subagentEvents = new EventBus(),
			gate = new SubagentGate(open.subagents),
			boundToolResult = resultBound(open.result_max);
		const parts =
			routes.size > 0 || open.worker_activity
				? new Parts(
						routes,
						open.model,
						open.subagents.models,
						selector,
						open.worker_activity ? sendFrame : undefined,
						// The engine's own per-subagent cap, which `open` does not set: 0, so a part has no time budget here.
						{ budget: cfgTaskMaxRuntimeMs.get(settings) },
					)
				: undefined;
		const browserTools = open.browser
			? [
					(await import("../packages/coding-agent/src/tools/browser")).createBrowserTool(
						open.browser,
						async text => (await keepMasked(masks, kept)([text]))?.[0],
					),
				]
			: [];
		const hostedSubagents: HostedSubagents = {
			modelForSize(size) {
				const choice = size && open.subagents.models?.[size];
				return selector(choice?.model ?? open.model, choice?.reasoning_effort);
			},
			agents: open.agents.map(agent => ({
				name: agent.name,
				description: agent.description,
				systemPrompt: agent.prompt,
				source: "bundled",
			})),
			systemPrompt: (role, context) => [
				open.subagent_prompt ?? open.system_prompt,
				prompt.render(subagentBlock, { role: role.trim(), context }).trim(),
			],
			customTools: [...createHostTools(open.tools, results, true), ...browserTools],
			toolCatalog,
			beforeRequest: (id, agent, signal) => gate.before(id, agent, signal),
			boundToolResult,
			...(parts && { parts }),
			...(open.async_jobs && {
				detachTask: async (request, signal) => {
					const reply = await detaches.request(
						id => ({
							type: "detach_task",
							id,
							call: request.call,
							label: request.label,
							task: request.task,
							context: request.context,
							...(request.agent !== undefined && { agent: request.agent }),
							...(request.agentPrompt !== undefined && { agent_prompt: request.agentPrompt }),
							...(request.size !== undefined && { size: request.size }),
						}),
						signal,
					);
					return { jobId: reply.job_id, error: reply.error };
				},
			}),
		};
		try {
			({ session } = await createAgentSession({
				onCommandStarted: open.worker_commands
					? (call, until) => sendFrame({ type: "command_started", call, until })
					: undefined,
				deliverBackground: result => engine.#deliverOwn(result, boundToolResult),
				cwd,
				agentDir,
				settings,
				authStorage,
				modelRegistry,
				model,
				subagentEventBus: subagentEvents,
				systemPrompt: open.system_prompt,
				thinkingLevel: THINKING[open.effort],
				customTools: [...createHostTools(open.tools, results), ...browserTools],
				hostedSubagents,
				boundToolResult,
				extensions: [
					createTurnBudgetExtension(() => gate.spent, open.subagents.turn_requests),
					createCompactionGateExtension(() => gate.paused),
					createAskExtension(hostToolNames, verdicts, gate),
					createDepthExtension(open.subagents.depth),
					createScratchNoteExtension(open.write),
					createToolLimitExtension(open.tool_limit, open.worker_commands, parts),
					createMaskExtension(hostToolNames, masks, searched, kept, guard),
				],
				sessionManager,
				...DISKLESS_SESSION_OPTIONS,
				// Headless sessions register every model at runtime and run no disk extension/tool/tree discovery.
				preloadedCustomToolPaths: [],
				preloadedExtensionPaths: [],
				hydrateStartupModelCaches: async () => {},
				workspaceTree: { rootPath: cwd, rendered: "", truncated: false, totalLines: 0, agentsMdFiles: [] },
				...(mcp && { enableMCP: true, mcpManager: mcp.manager, mcpTools: mcp.manager.getTools() }),
				hasUI: false,
				autoTitle: false,
				cacheWarming: "off",
				noDateCwdReminder: true,
			}));
		} catch (error) {
			setCommandRunGuard(undefined);
			await guard.close();
			if (mcp) await mcp.end(mcp.manager);
			throw error;
		}
		session.agent.setSteerSkipsWaitingCalls(true);
		const engine = new Engine(
			session,
			results,
			verdicts,
			masks,
			gate,
			sendFrame,
			hostToolNames.has("report"),
			open.round_limit,
			detaches,
		);
		session.yieldQueue?.register<CoreBackgroundEntry>(CORE_BACKGROUND_MESSAGE_TYPE, {
			skipIdleFlush: true,
			isStale: entry => engine.#deliveredBackgroundIds.has(entry.id) || entry.own?.isStale() === true,
			build: entries => {
				if (entries.length === 0) return null;
				entries.sort((a, b) => (a.own?.order ?? 0) - (b.own?.order ?? 0));
				const deliveredAt = Date.now();
				for (const entry of entries) entry.deliveredAt = deliveredAt;
				const content = prompt
					.render(backgroundResultTemplate, { multiple: entries.length > 1, items: entries })
					.trim();
				return {
					role: "custom",
					customType: CORE_BACKGROUND_MESSAGE_TYPE,
					content,
					display: false,
					attribution: "agent",
					details: {
						notifications: entries.map(entry => ({
							id: entry.id,
							observedAt: entry.observed_at,
							queuedAt: entry.queued_at,
							deliveredAt,
						})),
					},
					timestamp: deliveredAt,
				};
			},
		});
		// A summary request reports its usage as it is journaled, before the entry is written.
		const journal = sessionManager.appendModelUsage.bind(sessionManager);
		sessionManager.appendModelUsage = (usage, owner) => {
			if (usage.purpose.startsWith("compaction:")) engine.#summarized(usage);
			return journal(usage, owner);
		};
		subagentEvents.on(TASK_SUBAGENT_LIFECYCLE_CHANNEL, payload =>
			engine.#subagentStarted(payload as SubagentLifecyclePayload),
		);
		subagentEvents.on(TASK_SUBAGENT_EVENT_CHANNEL, payload => engine.#subagentEvent(payload as SubagentEventPayload));
		engine.#mcp = mcp;
		engine.#parts = parts;
		engine.#guard = guard;
		return engine;
	}

	handle(frame: FollowingFrame): void {
		if (frame.type === "note") {
			if (this.#turn.phase === "stopping") return;
			this.#says++;
			const id = this.#turn.phase === "idle" ? this.#start() : this.#turn.id;
			const queued = this.#note(frame.note_id, frame.text)
				.catch(error => this.#failed(id, error))
				.finally(() => {
					this.#queuing.delete(queued);
					void this.#settle.check();
				});
			this.#queuing.add(queued);
			return;
		}
		if (frame.type === "say" || frame.type === "retry") {
			if (this.#turn.phase === "stopping") this.#turn.held.push(frame);
			else {
				this.#says++;
				if (frame.type === "say") this.#say(frame);
				else this.#retry(frame);
			}
		} else if (frame.type === "stop") this.#stop();
		else if (frame.type === "hold") {
			if (this.#turn.phase === "running") {
				// Hard holds and holds superseding an active freshness gate stop immediately even
				// while background processes run, so an unvalidated gated result is never sent.
				if (this.#turn.hold !== "sent" && (frame.hard === true || this.#gatedResults.size > 0)) {
					this.#turn.hold = "reached";
					this.#session.clearQueue();
					this.#session.yieldQueue?.clear(CORE_BACKGROUND_MESSAGE_TYPE);
				} else {
					this.#turn.hold ??= "armed";
				}
				if (frame.keep_subagents !== true) this.#subagents.pause();
				this.#releaseAllGates(false);
			}
		} else if (frame.type === "tool_result") {
			this.#gateResult(frame);
			this.#results.deliver(frame.id, frame);
		} else if (frame.type === "verdict") {
			this.#gateResult(frame);
			this.#verdicts.deliver(frame.id, frame);
		}
		else if (frame.type === "counted") this.#subagents.counted(frame.id);
		else if (frame.type === "continue") this.#releaseGate(frame.id, true);
		else if (frame.type === "detach_accepted") this.#detaches.deliver(frame.id, frame);
		else if (frame.type === "background_result") this.#enqueueBackground(frame.items);
		else this.#masks.deliver(frame.id, frame);
	}

	async endMcp(): Promise<void> {
		if (this.#mcp) await this.#mcp.end(this.#mcp.manager);
	}
	async close(): Promise<void> {
		await this.endMcp();
		await this.#session.dispose();
		setCommandRunGuard(undefined);
		await this.#guard?.close();
	}

	async #note(note_id: string, text: string): Promise<void> {
		const taken = await this.#session.joinActiveTurn(text);
		if (this.#turn.phase !== "running") return;
		if (!taken) await this.#session.followUp(text);
		this.#send({ type: "noted", note_id, outcome: taken ? "taken" : "queued" });
	}

	#say(frame: SayFrame): void {
		// During prompt setup the session still looks idle. A steer would start its own run.
		if (this.#turn.phase === "running" && !this.#agentStarted) {
			this.#turn.pending.push(frame);
			return;
		}
		const text = frame.notes === undefined ? frame.text : `${frame.notes}\n\n${frame.text}`;
		if (this.#turn.phase === "running") {
			if (this.#turn.hold === "reached" || this.#turn.hold === "sent") {
				if (frame.ack !== undefined) this.#send({ type: "steered", ack: frame.ack });
				return;
			}
			const id = this.#turn.id;
			const ack = frame.ack;
			const queued = (
				frame.when === "now"
					? this.#session.steer(text, frame.images, { keepBytes: true })
					: this.#session.followUp(text, frame.images)
			)
				.then(() => {
					if (ack !== undefined) this.#send({ type: "steered", ack });
				})
				.catch(error => {
					if (ack !== undefined) this.#send({ type: "steered", ack });
					this.#failed(id, error);
				})
				.finally(() => {
					this.#queuing.delete(queued);
					void this.#settle.check();
				});
			this.#queuing.add(queued);
			return;
		}
		if (frame.ack !== undefined) this.#send({ type: "steered", ack: frame.ack });
		this.#subagents.newTurn();
		const id = this.#start();
		this.#session
			.prompt(text, { images: frame.images, acceptTerminalEmptyStop: frame.may_end_empty })
			.catch(error => this.#failed(id, error));
	}

	#retry(frame: RetryFrame): void {
		if (frame.images === false) cfgImagesBlockImages.override(this.#session.settings, true);
		if (this.#turn.phase !== "idle") return;
		const failure = this.#failure,
			reopened = this.#turnCount === 0,
			id = this.#start();
		const nothing = () => this.#failed(id, "there is no failed turn to run again", failure);
		if (!failure && !reopened) return nothing();
		this.#session
			.retry({ replayTools: false, acceptTerminalEmptyStop: frame.may_end_empty })
			.then(async started => {
				if (started) await this.#session.waitForIdle();
				if (!this.#agentStarted) nothing();
			})
			.catch(error => {
				logger.error("lina: the retry did not run", { error: String(error) });
				nothing();
			});
	}

	// Install result gates while a soft hold is armed too, because a live background
	// process allows continuation until the gate is cleared or the hold turns hard.
	#gateResult(frame: ToolResultFrame | VerdictFrame): void {
		if (
			frame.gate === true &&
			this.#turn.phase === "running" &&
			this.#turn.hold !== "reached" &&
			this.#turn.hold !== "sent"
		) {
			this.#gatedResults.set(frame.id, Promise.withResolvers<boolean>());
		}
	}

	#releaseGate(id: string, ok: boolean): void {
		const entry = this.#gatedResults.get(id);
		if (!entry) return;
		this.#gatedResults.delete(id);
		entry.resolve(ok);
	}

	#releaseAllGates(ok: boolean): void {
		const entries = [...this.#gatedResults.values()];
		this.#gatedResults.clear();
		for (const entry of entries) entry.resolve(ok);
	}

	async #awaitResultGates(signal?: AbortSignal): Promise<boolean> {
		const late = Promise.withResolvers<false>();
		const timer = setTimeout(() => late.resolve(false), RESULT_GATE_WAIT_MS);
		const cancelled = () => late.resolve(false);
		signal?.addEventListener("abort", cancelled, { once: true });
		try {
			while (this.#gatedResults.size > 0 && !signal?.aborted) {
				const pending = [...this.#gatedResults.values()].map(entry => entry.promise);
				const all = Promise.all(pending).then(results => results.every(Boolean) && !signal?.aborted);
				const ok = await Promise.race([all, late.promise]);
				if (!ok) {
					this.#releaseAllGates(false);
					return false;
				}
			}
			return !signal?.aborted;
		} finally {
			clearTimeout(timer);
			signal?.removeEventListener("abort", cancelled);
		}
	}

	async #gate(signal?: AbortSignal): Promise<{ stop: true } | undefined> {
		const turn = this.#turn;
		if (turn.phase !== "running") return undefined;
		if (this.#roundLimit !== undefined && this.#rounds >= this.#roundLimit) {
			turn.capped = true;
			return { stop: true };
		}
		if (this.#turn.hold !== "reached" && this.#turn.hold !== "sent" && this.#gatedResults.size > 0) {
			const ok = await this.#awaitResultGates(signal);
			if (this.#turn.phase !== "running" || this.#turn.id !== turn.id) return { stop: true };
			if (!ok) {
				// A rejected freshness gate stops continuation even if a background process keeps hold armed.
				if (this.#turn.hold === "armed") {
					this.#turn.hold = "reached";
					this.#session.clearQueue();
					this.#session.yieldQueue?.clear(CORE_BACKGROUND_MESSAGE_TYPE);
				}
				return { stop: true };
			}
		}
		if (this.#turn.phase !== "running" || this.#turn.id !== turn.id) return undefined;
		if (this.#turn.hold) {
			if (this.#turn.hold === "armed") {
				const sid = this.#session.sessionManager.getSessionId();
				if (listLeftoverProcesses(sid, heldShellProcesses(sid), []).length === 0) {
					this.#turn.hold = "reached";
					this.#session.clearQueue();
					this.#session.yieldQueue?.clear(CORE_BACKGROUND_MESSAGE_TYPE);
				}
			}
			if (this.#turn.hold !== "armed") return { stop: true };
		}
		this.#rounds++;
		return undefined;
	}

	async #held(id: number): Promise<void> {
		await this.#session.settleInFlightMessagePersistence();
		const turn = this.#turn;
		if (turn.phase !== "running" || turn.id !== id || turn.hold !== "reached") return;
		turn.hold = "sent";
		this.#send({ type: "held" });
	}

	#start(): number {
		const id = ++this.#turnCount;
		this.#releaseAllGates(false);
		this.#turn = { phase: "running", id, pending: [] };
		this.#agentStarted = false;
		this.#lastAnswer = undefined;
		this.#failure = undefined;
		return id;
	}

	#stop(): void {
		if (this.#turn.phase === "idle") return;
		if (this.#turn.phase === "stopping") {
			for (const held of this.#turn.held) {
				if (held.type === "say" && held.ack !== undefined) this.#send({ type: "steered", ack: held.ack });
			}
			this.#says += this.#turn.held.length;
			this.#turn.held.length = 0;
			return;
		}
		const id = this.#turn.id;
		this.#turn = { phase: "stopping", id, held: [] };
		void this.#abort(id);
	}

	async #abort(id: number): Promise<void> {
		const err = new Error("stopped");
		this.#results.cancelAll(err);
		this.#verdicts.cancelAll(err);
		this.#masks.cancelAll(err);
		this.#detaches.cancelAll(err);
		this.#subagents.pause();
		this.#releaseAllGates(false);
		if (this.#queuing.size > 0) await Promise.all(this.#queuing);
		this.#session.clearQueue();
		this.#session.yieldQueue?.clear(CORE_BACKGROUND_MESSAGE_TYPE);
		await this.#session.abort();
		await this.#settle.check();
		this.#settled(id);
	}

	#enqueueBackground(items: readonly BackgroundItem[]): void {
		if (this.#turn.phase !== "running") return;
		for (const item of items) {
			if (this.#deliveredBackgroundIds.has(item.id) || this.#queuedBackgroundIds.has(item.id)) continue;
			this.#queueBackground({ ...item }).catch(() => {});
		}
	}

	/** Settles once the entry is in a model request; rejects when the turn ended first or another way brought it. */
	async #queueBackground(entry: CoreBackgroundEntry): Promise<void> {
		this.#queuedBackgroundIds.add(entry.id);
		try {
			await this.#session.yieldQueue.enqueueWithReceipt<CoreBackgroundEntry>(CORE_BACKGROUND_MESSAGE_TYPE, entry);
		} finally {
			this.#queuedBackgroundIds.delete(entry.id);
		}
		this.#deliveredBackgroundIds.add(entry.id);
		this.#send({
			type: "background_delivered",
			ids: [entry.id],
			delivered_at: entry.deliveredAt ?? Date.now(),
		});
	}

	/**
	 * A result of the session's own background work (a detached kernel cell) reaches the model the way the core's do.
	 * No tool result carries it, so it is masked and bounded here as a tool result is.
	 */
	async #deliverOwn(own: BackgroundDelivery, bound: (result: AgentToolResult<unknown>) => AgentToolResult<unknown>) {
		const text = await maskText(this.#masks, own.text).catch(() => NOT_MASKED);
		const { content } = bound({ content: [{ type: "text", text }] });
		if (this.#turn.phase !== "running") throw new Error("the turn ended");
		await this.#queueBackground({
			id: own.id,
			label: own.label,
			status: own.status,
			text: content.flatMap(part => (part.type === "text" ? [part.text] : [])).join("\n"),
			observed_at: own.observedAt,
			queued_at: Date.now(),
			own,
		});
	}

	#onEvent(event: AgentSessionEvent): void {
		this.#settle.observe(event);
		if (event.type === "agent_start") {
			this.#agentStarted = true;
			if (this.#turn.phase === "running") {
				for (const frame of this.#turn.pending.splice(0)) this.#say(frame);
			}
		} else if (event.type === "message_update") {
			this.#streamed(event.assistantMessageEvent);
			this.#cards?.stream(event.assistantMessageEvent);
		} else if (event.type === "message_end" && event.message.role === "assistant") {
			this.#cards?.reconcileCallIds(event.message);
			this.#answered(event.message, event.abortedBeforeModel);
		} else if (event.type === "tool_execution_end" && !event.isError)
			this.#emitRead(event.toolName, event.toolCallId, event.result);
	}

	#emitRead(tool: string, call: string, result: unknown): void {
		const r = result as
			| {
					content?: { type: string; text?: string }[];
					details?: WithReadOriginals & WithMcpOriginal & { error?: string };
			  }
			| undefined;
		if (tool === "read") {
			for (const original of r?.details?.[kReadOriginals] ?? []) {
				const { kind, source, text, finalUrl, failure } = original;
				if (failure)
					this.#send({
						type: "read_failed",
						tool,
						call,
						source,
						final_url: finalUrl,
						code: failure.code,
						status: failure.status,
						retry_after_s: failure.retryAfterS,
					});
				// A page with no text was still read; the core keeps that it was empty. A failed one has text when its source
				// was read raw.
				if (text !== "" || (kind === "web_page" && !failure)) this.#sendRead(tool, call, kind, source, text, original);
			}
			delete r?.details?.[kReadOriginals];
		} else if ((tool === "web_search" || tool === "browser") && r?.details?.error === undefined) {
			const text = (r?.content ?? []).flatMap(p => (p.type === "text" && p.text ? [p.text] : [])).join("\n");
			if (text !== "") this.#sendRead(tool, call, "tool_result", tool, text);
		} else if (this.#mcp) {
			const o = this.#mcp.readOriginal(r?.details);
			if (o) this.#sendRead(tool, call, o.kind, o.source, o.text);
		}
	}

	#streamed(event: AssistantMessageEvent): void {
		if (event.type !== "text_start" && event.type !== "text_delta" && event.type !== "toolcall_delta") return;
		const { timestamp } = event.partial;
		if (this.#streaming?.answer !== timestamp) this.#streaming = { answer: timestamp, textParts: 0 };
		const streaming = this.#streaming,
			answer = String(timestamp);
		if (event.type === "text_start") {
			if (streaming.textParts++ > 0) this.#send({ type: "piece", answer, text: "\n" });
			return;
		}
		streaming.firstTokenMs ??= nonNegativeMs(Date.now() - timestamp);
		if (event.type === "text_delta") this.#send({ type: "piece", answer, text: event.delta });
	}

	#answered(message: AssistantMessage, abortedBeforeModel?: boolean): void {
		this.#lastAnswer = message;
		const streaming = this.#streaming;
		this.#streaming = undefined;
		// The abort closes the turn, but only a request that started has usage.
		if (abortedBeforeModel) return;
		const firstTokenMs = streaming && streaming.answer === message.timestamp ? streaming.firstTokenMs : undefined;
		this.#sendUsage(message, firstTokenMs);
	}

	// The `started` frame of a subagent comes before its first event, and names the call of this session that started it.
	#subagentStarted({ id, status, parentToolCallId, index }: SubagentLifecyclePayload): void {
		if (status !== "started" || parentToolCallId === undefined) return;
		this.#subagentCalls.set(id, parentToolCallId);
		this.#parts?.started(id, { call: parentToolCallId, index });
	}

	// A subagent's request is spent on the turn that started it, but it is not this session's last answer and not its stream.
	// What it reads is kept under the `task` call that started it, which is the call with a row in the conversation.
	#subagentEvent({ id, event, size, reasoningEffort }: SubagentEventPayload): void {
		if (event.type === "message_end" && event.message.role === "assistant") {
			if (this.#subagents.stopped(id, event.message.stopReason) || event.abortedBeforeModel) return;
			const selection =
				size === undefined
					? "inherit:omitted"
					: this.#subagents.limits.models?.[size]
						? `subagent.${size}`
						: `inherit:unmapped:${size}`;
			this.#sendUsage(event.message, undefined, { subagent: true, selection, reasoning_effort: reasoningEffort });
			this.#parts?.answered(id, event.message);
		} else if (event.type === "tool_execution_end") {
			this.#parts?.progressed(id, event.toolCallId);
			if (event.isError) return;
			const call = this.#subagentCalls.get(id);
			if (call !== undefined) this.#emitRead(event.toolName, call, event.result);
		}
	}

	// A summary request is spent on the turn but is no answer of it: the session journals it, and this reports it as it does.
	#summarized({ duration, ttft, ...message }: ModelUsageRecord): void {
		const timestamp = Date.now() - nonNegativeMs(duration ?? 0);
		this.#sendUsage({ ...message, timestamp }, ttft === undefined ? undefined : nonNegativeMs(ttft), {
			compaction: true,
		});
	}

	/** One frame for each HTTP request of `message`: those another request replaced, then its own. */
	#sendUsage(
		message: Omit<PriorRequest, "duration"> &
			Pick<Partial<AssistantMessage>, "errorMessage" | "stopDetails" | "priorRequests">,
		firstTokenMs?: number,
		marks?: UsageMarks,
	): void {
		let sentAt = message.timestamp;
		for (const prior of message.priorRequests ?? []) {
			const duration = nonNegativeMs(prior.duration ?? 0);
			this.#sendRequestUsage(prior, prior.timestamp, duration, undefined, marks);
			sentAt = Math.max(sentAt, prior.timestamp + duration);
		}
		const first = firstTokenMs === undefined ? undefined : nonNegativeMs(firstTokenMs - (sentAt - message.timestamp));
		this.#sendRequestUsage(message, sentAt, nonNegativeMs(Date.now() - sentAt), first, marks);
	}

	#sendRequestUsage(
		message: Omit<PriorRequest, "duration" | "timestamp"> &
			Pick<Partial<AssistantMessage>, "errorMessage" | "stopDetails">,
		startedAt: number,
		durationMs: number,
		firstTokenMs: number | undefined,
		marks: UsageMarks | undefined,
	): void {
		const { usage } = message;
		this.#send({
			type: "usage",
			model: message.model,
			input: usage.input,
			output: usage.output,
			cache_read: usage.cacheRead,
			cache_write: usage.cacheWrite,
			...(usage.cache && {
				cache: {
					provider: usage.cache.provider,
					eligible_prefix_tokens: usage.cache.eligiblePrefixTokens,
					new_suffix_write_tokens: usage.cache.newSuffixWriteTokens,
					write_micro_usd_per_mtok: usage.cache.writeMicroUsdPerMtok,
					expires_at: usage.cache.expiresAt,
				},
			}),
			provided: usage.provided ?? [],
			measured: usage.measured === true,
			...(usage.promptTokens !== undefined && { prompt_tokens: usage.promptTokens }),
			...(usage.cost.total > 0 && { cost: usage.cost.total }),
			started_at: startedAt,
			duration_ms: durationMs,
			...(firstTokenMs !== undefined && { first_token_ms: firstTokenMs }),
			failed: message.stopReason === "error",
			...(message.sentRequestId !== undefined && { request: message.sentRequestId }),
			// The core refuses a report that names anything but a model id, which would end the run: such a name is left out.
			...(message.responseModel !== undefined &&
				MODEL_ID.test(message.responseModel) && { response_model: message.responseModel }),
			...(message.stopReason === "error" && {
				failure: recordedKind(message, extractRetryHint(undefined, message.errorMessage)),
				...(message.gatewayStatus !== undefined && { status: message.gatewayStatus }),
			}),
			...marks,
		});
	}

	#sendRead(
		tool: string,
		call: string,
		kind: ReadFrame["kind"],
		source: string,
		text: string,
		{ finalUrl, feed, noText, raw, needsJavascript }: Partial<ReadOriginal> = {},
	): void {
		const stored = text.replaceAll("\0", "\ufffd"),
			bytes = Buffer.byteLength(stored);
		this.#send({
			type: "read",
			tool,
			call,
			kind,
			source,
			final_url: finalUrl,
			...(noText && { no_text: true }),
			...(raw && { raw: true }),
			...(needsJavascript && { needs_javascript: true }),
			...(bytes > WHOLE_LIMIT
				? { sha256: new Bun.CryptoHasher("sha256").update(stored).digest("hex"), bytes }
				: { text: stored, feed }),
		});
	}

	#agentSettled(): void {
		const turn = this.#turn;
		if (turn.phase === "idle" || !this.#agentStarted) return;
		if (turn.phase === "running" && (turn.hold === "reached" || turn.hold === "sent")) void this.#held(turn.id);
		else this.#settled(turn.id);
	}

	#finishTurn(ending: Ending): void {
		this.#turn = { phase: "idle" };
		this.#session.yieldQueue?.clear(CORE_BACKGROUND_MESSAGE_TYPE);
		const says = this.#says;
		this.#says = 0;
		this.#send({ type: "settled", says, ...ending });
	}

	#settled(id: number): void {
		const turn = this.#turn;
		if (turn.phase === "idle" || turn.id !== id) return;
		const answer = this.#lastAnswer;
		if (turn.phase === "stopping" || answer?.stopReason === "aborted") {
			this.#finishTurn({ outcome: "stopped" });
			if (turn.phase === "stopping") for (const held of turn.held) this.handle(held);
			return;
		}
		if (turn.phase === "running" && turn.capped) return this.#finishTurn({ outcome: "round_limit" });
		if (answer?.stopReason !== "error") return this.#finishTurn({ outcome: "completed" });
		const message = answer.errorMessage ?? "the model call failed",
			retryAfter = extractRetryHint(undefined, message);
		const error: SettledError = {
			message,
			...(answer.errorStatus !== undefined && { status: answer.errorStatus }),
			...(retryAfter !== undefined && { retry_after_ms: retryAfterMs(retryAfter) }),
			...(this.#sentImages() && { images: true }),
		};
		this.#failure = error;
		this.#finishTurn({ outcome: "failed", error });
	}

	#sentImages(): boolean {
		const model = this.#session.model;
		if (!model || !sendsImageInputOnWire(model) || cfgImagesBlockImages.get(this.#session.settings)) return false;
		return this.#session.messages.some(
			m => "content" in m && Array.isArray(m.content) && m.content.some(p => p.type === "image"),
		);
	}

	#failed(id: number, error: unknown, again?: SettledError): void {
		if (this.#turn.phase !== "running" || this.#turn.id !== id) return;
		const failed = again ?? { message: error instanceof Error ? error.message : String(error) };
		this.#failure = again;
		this.#finishTurn({ outcome: "failed", error: { ...failed, model_call: false } });
	}
}
