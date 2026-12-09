/**
 * One session driven by frames: built from `open` with the SDK, taking its prompt, tools and
 * models from the frame and nothing from the home folder. Events of the session leave as frames.
 */
import * as path from "node:path";
import { ThinkingLevel } from "@oh-my-pi/pi-agent-core";
import { type Api, type AssistantMessage, type AssistantMessageEvent, AuthStorage } from "@oh-my-pi/pi-ai";
import { sendsImageInputOnWire } from "@oh-my-pi/pi-ai/providers/vision-guard";
import { extractRetryHint, logger } from "@oh-my-pi/pi-utils";
import { ModelRegistry } from "../packages/coding-agent/src/config/model-registry";
import { setCommandConfigValuesEnabled } from "../packages/coding-agent/src/config/resolve-config-value";
import { Settings } from "../packages/coding-agent/src/config/settings";
import { heldShellProcesses } from "../packages/coding-agent/src/exec/bash-executor";
import { setHostCommandEnv } from "../packages/coding-agent/src/tools/bash";
import { listLeftoverProcesses } from "../packages/coding-agent/src/exec/session-processes";
import type { MCPManager } from "../packages/coding-agent/src/mcp/manager";
import { createAgentSession, DISKLESS_SESSION_OPTIONS } from "../packages/coding-agent/src/sdk";
import type { AgentSession, AgentSessionEvent } from "../packages/coding-agent/src/session/agent-session";
import { createInterruptedToolResults, createInterruptedTurnAbortMessage } from "../packages/coding-agent/src/session/exit-diagnostics";
import { SessionManager } from "../packages/coding-agent/src/session/session-manager";
import { RpcSessionSettleWatcher } from "../packages/coding-agent/src/session/session-settle";
import { cfgImagesBlockImages } from "../packages/coding-agent/src/session/settings";
import { kReadOriginals, type WithReadOriginals } from "../packages/coding-agent/src/tools/details/read-originals";
import { setReadPathVariantsEnabled } from "../packages/coding-agent/src/tools/path-utils";
import { setSearchGate } from "../packages/coding-agent/src/tools/search-gate";
import {
	type CoreFrame,
	type EngineFrame,
	FrameError,
	type Effort,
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
	createHostTools,
	createMaskExtension,
	createScratchNoteExtension,
	createSearchGate,
	createToolLimitExtension,
	Replies,
} from "./host-tools";
import { createEndedResultsExtension, endedResults } from "./ended";
import { connectMcp, endMcp, kMcpOriginal, type WithMcpOriginal } from "./mcp";
import { FrameSessionStorage } from "./session-lines";

/** What a secret's value becomes, as the core writes it (`redact::SECRET`). */
const SECRET_MASK = "«redacted-secret»";

/** The level the engine runs a session at for each effort the core names. */
const THINKING: Record<Effort, ThinkingLevel> = {
	none: ThinkingLevel.Off,
	minimal: ThinkingLevel.Minimal,
	low: ThinkingLevel.Low,
	medium: ThinkingLevel.Medium,
	high: ThinkingLevel.High,
	xhigh: ThinkingLevel.XHigh,
	max: ThinkingLevel.Max,
};

/** The core keeps a longer original by its digest and size alone (`large_files::POINTER_LIMIT`). */
const WHOLE_LIMIT = 8 * 1024 * 1024;

/** The longest a timer can wait: a verdict waits for a person, not for the 30 s default budget. */
const NO_HANDLER_TIMEOUT_MS = 2 ** 31 - 1;

type FollowingFrame = Exclude<CoreFrame, { type: "open" | "line" }>;

/**
 * Where the one turn at a time stands. A `stop` moves a running turn to `stopping`, which holds the
 * says and retries read since: they were not read before the stop, so they run once its `settled` is out.
 * A `hold` is `armed` until a model request is refused (`reached`), and `sent` once `held` is out.
 */
type Turn =
	| { phase: "idle" }
	| { phase: "running"; id: number; hold?: "armed" | "reached" | "sent" }
	| { phase: "stopping"; id: number; held: Array<SayFrame | RetryFrame> };

export class Engine {
	readonly #session: AgentSession;
	readonly #results: Replies<ToolResultFrame>;
	readonly #verdicts: Replies<VerdictFrame>;
	readonly #masks: Replies<MaskedFrame>;
	readonly #settle: RpcSessionSettleWatcher;
	readonly #send: (frame: EngineFrame) => void;
	/** The session's MCP servers, when `open` listed any. */
	#mcp: MCPManager | undefined;
	#turn: Turn = { phase: "idle" };
	/** Numbers the turns; every async continuation of a turn carries its number and is ignored once the turn is over. */
	#turnCount = 0;
	/** Whether the open turn's agent run has begun: a settle seen before that belongs to an earlier turn. */
	#agentStarted = false;
	/** `say` and `retry` frames read since the last `settled`; the core counts them to know when it is idle. */
	#says = 0;
	/** Says of the running turn not on the session's queues yet: one with images waits for them to be prepared. */
	#queuing = new Set<Promise<void>>();
	/** The failure the last `settled` carried, until another turn starts: what `retry` runs again. */
	#failure: SettledError | undefined;
	#lastAnswer: AssistantMessage | undefined;
	/** The assistant message streaming now, named by its `timestamp`, which its session line carries too. */
	#streaming: { answer: number; textParts: number; firstTokenMs?: number } | undefined;

	/** `send` is where the engine's own frames go; a test reads them without a pipe. */
	constructor(
		session: AgentSession,
		results: Replies<ToolResultFrame>,
		verdicts: Replies<VerdictFrame>,
		masks: Replies<MaskedFrame>,
		send: (frame: EngineFrame) => void = sendFrame,
	) {
		this.#send = send;
		this.#session = session;
		this.#results = results;
		this.#verdicts = verdicts;
		this.#masks = masks;
		this.#settle = new RpcSessionSettleWatcher(session, () => this.#agentSettled());
		session.subscribe(event => this.#onEvent(event));
		// The gate of this session's agent alone, so a subagent's request is never held. Unlike an extension's
		// `context` handler it has no time budget after which the request goes out anyway, and the loop ends the
		// run having recorded the messages it had already taken in. Installed now: a gate added mid-run is not read.
		session.agent.addBeforeModelCall(() => this.#gate());
	}

	/** `stored` are the lines of the session being reopened, as the core sent them; none starts a new session. */
	static async start(open: OpenFrame, agentDir: string, stored: readonly string[]): Promise<Engine> {
		// A key such as `!cmd` would run a command; keys here are values the core sent.
		setCommandConfigValuesEnabled(false);
		// The core judged the path a call names. The engine would otherwise also try that path with its shell
		// escapes removed and in the spellings macOS gives a file name, and open whichever exists.
		setReadPathVariantsEnabled(false);
		const index = open.models.findIndex(spec => spec.id === open.model);
		const settings = Settings.isolated({
			"extensionHandlers.toolCallTimeoutMs": NO_HANDLER_TIMEOUT_MS,
			// The core owns retries: it reads the wait from `settled` and decides.
			"retry.enabled": false,
			// The HTTP client would send a failed request again, up to six times, before the failure counts.
			"retry.maxHttpAttempts": 1,
			// The `wait` tool lists background services through a per-user daemon that it starts, in the home folder.
			"launch.enabled": false,
			// A subagent on a worker thread loses the `ask` hook at the thread boundary, so every subagent stays
			// on the main thread, where it inherits the hook. Without this, only the order of two lines in the
			// CLI keeps the worker threads from starting.
			"task.workerThreads": 0,
			// An isolated task builds its session with none of the parent's hooks.
			"task.isolation.enabled": false,
			"eval.py": false,
			"eval.js": false,
			// The core judged the path a read names; a missing one must not be read as another file.
			"read.recoverMissingPath": false,
			// The model reads a tool's output only in the call's result, which the core redacts. A command that
			// runs on in the background would report in a message of the engine's own.
			"async.enabled": false,
			"bash.autoBackground.enabled": false,
			// A process a command left running is still killed when the session ends (`bash.reapBackground`),
			// but the engine adds no message about it and asks the model nothing by itself.
			"bash.remindBackground": false,
			// Each of these would send a request the core did not ask for or change the session by the
			// engine's own decision: the engine's own summary of a long session, the pruning of
			// stale reads, a stream interrupted to inject a rule and sent again, an answer that repeats itself
			// cut and asked again (a second repeat fails the turn), a model describing an image, notices
			// added to what the person said, and the reminder about open todo items, which at the end of a turn
			// asks the model again and in a long turn adds a message (`todo.midRunNudges` reads this one too).
			"compaction.enabled": false,
			"compaction.supersedeReads": false,
			"compaction.dropUseless": false,
			"ttsr.enabled": false,
			"model.loopGuard.enabled": false,
			"images.describeForTextModels": false,
			"magicKeywords.enabled": false,
			"todo.reminders": false,
			// A new todo list would have a model name the session again, in two requests, though `autoTitle` is off.
			"title.refreshOnReplan": false,
			// The `task` agent's own level is `auto`: before a subagent's first request a model would be asked which
			// level to run it at, in up to three requests per model it tries. A level on its model runs it at the
			// session's level, and on the session's model.
			"task.agentModelOverrides": { task: `lina-${index}/${open.model}:${THINKING[open.effort]}` },
			// LINA has no `worktree` subcommand on `lina-engine`.
			"worktree.clone": false,
			// The default hosts a server in a per-user daemon that outlives the session.
			"mcp.shared": false,
		});
		const authStorage = await AuthStorage.create(path.join(agentDir, "agent.db"));
		const modelRegistry = new ModelRegistry(authStorage, path.join(agentDir, "models.yml"), {
			ignoreLocalModelConfig: true,
			settings,
			cacheDbPath: path.join(agentDir, "models.db"),
		});
		open.models.forEach((spec, index) => {
			// The name carries the `lina` endpoint type, whose catalog rules (`providers/lina.kdl`) give every
			// model the gateway's effort ladder and its `reasoning_effort` dialect.
			const provider = `lina-${index}`;
			// Models without a key are reached keyless, like a local gateway.
			authStorage.keys.setRuntime(provider, spec.api_key ?? "N/A");
			modelRegistry.registerProvider(provider, {
				baseUrl: spec.base_url,
				apiKey: spec.api_key ?? "N/A",
				api: spec.api as Api,
				// On the provider, so a subagent's requests in the session name it too.
				headers: { "session-id": open.session },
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
			});
		});
		const model = index < 0 ? undefined : modelRegistry.find(`lina-${index}`, open.model);
		if (!model) throw new FrameError("failed", `open.model "${open.model}" is not in open.models`);

		const results = new Replies<ToolResultFrame>("c");
		const verdicts = new Replies<VerdictFrame>("a");
		const masks = new Replies<MaskedFrame>("m");
		// A search's files go through the read rules one by one, as a read of each would.
		setSearchGate(createSearchGate(verdicts));
		const hostToolNames = new Set(open.tools.map(tool => tool.name));
		const hostTools = createHostTools(open.tools, results);
		const cwd = process.cwd();
		const storage = new FrameSessionStorage();
		const sessionDir = path.join(agentDir, "sessions");
		let sessionManager: SessionManager;
		if (stored.length > 0) {
			const file = path.join(sessionDir, "session.jsonl");
			storage.seed(file, stored);
			sessionManager = await SessionManager.open(file, sessionDir, storage, {
				initialCwd: cwd,
				suppressBreadcrumb: true,
			});
			// The core ends an engine by killing it, so no exit is recorded for a turn it cut off, and the
			// other path that closes such a turn also sends a request. Here the old calls are closed with
			// lines and the next `say` starts the turn.
			const branch = sessionManager.getBranch();
			const abort = createInterruptedTurnAbortMessage(
				branch,
				{ api: model.api, provider: model.provider, model: model.id },
				{ assumeExit: true },
			);
			if (abort) {
				for (const result of createInterruptedToolResults(branch)) sessionManager.appendMessage(result);
				sessionManager.appendMessage(abort);
			}
		} else {
			sessionManager = SessionManager.create(cwd, sessionDir, storage);
			// The title slot and header leave now, so each later entry leaves as its own line when it is made.
			await sessionManager.ensureOnDisk();
		}
		// The commands `bash` runs get these and nothing else of the engine does: not this process's environment,
		// so neither an MCP server nor anything the engine starts on its own sees them. A long output is saved to a
		// file as the command runs, before the core masks the result, so the tool masks these itself.
		setHostCommandEnv(open.env, SECRET_MASK);
		const mcp = open.mcp_servers.length > 0 ? await connectMcp(open.mcp_servers, cwd) : undefined;
		let session: AgentSession;
		try {
			({ session } = await createAgentSession({
				cwd,
				agentDir,
				settings,
				authStorage,
				modelRegistry,
				model,
				systemPrompt: open.system_prompt,
				thinkingLevel: THINKING[open.effort],
				customTools: hostTools,
				extensions: [
					createAskExtension(hostToolNames, verdicts),
					createScratchNoteExtension(),
					createToolLimitExtension(open.tool_limit),
					createMaskExtension(hostToolNames, masks, Object.keys(open.env).length > 0),
					createEndedResultsExtension(endedResults(stored.slice(0, open.ended_lines))),
				],
				sessionManager,
				...DISKLESS_SESSION_OPTIONS,
				...(mcp && { enableMCP: true, mcpManager: mcp, mcpTools: mcp.getTools() }),
				hasUI: false,
				autoTitle: false,
				// A warming request replays the last prompt while the session is idle.
				cacheWarming: "off",
				noDateCwdReminder: true,
			}));
		} catch (error) {
			if (mcp) await endMcp(mcp);
			throw error;
		}
		// A message the person sends during a round keeps the calls that wait for an earlier one from running, as on
		// the core's former loop: they did not start, and the model reads the message first.
		session.agent.setSteerSkipsWaitingCalls(true);
		const engine = new Engine(session, results, verdicts, masks);
		if (mcp) {
			// The session follows and closes only a manager it made itself.
			mcp.setOnToolsChanged(tools => session.refreshMCPTools(tools));
			engine.#mcp = mcp;
		}
		return engine;
	}

	handle(frame: FollowingFrame): void {
		switch (frame.type) {
			case "say":
				if (this.#turn.phase === "stopping") this.#turn.held.push(frame);
				else this.#say(frame);
				return;
			case "retry":
				if (this.#turn.phase === "stopping") this.#turn.held.push(frame);
				else this.#retry(frame);
				return;
			case "stop":
				this.#stop();
				return;
			case "hold":
				if (this.#turn.phase === "running") this.#turn.hold ??= "armed";
				return;
			case "tool_result":
				this.#results.deliver(frame.id, frame);
				return;
			case "verdict":
				this.#verdicts.deliver(frame.id, frame);
				return;
			case "masked":
				this.#masks.deliver(frame.id, frame);
				return;
		}
	}

	/** Ends the session's MCP servers; every way out of the engine goes through this. */
	async endMcp(): Promise<void> {
		if (this.#mcp) await endMcp(this.#mcp);
	}

	async close(): Promise<void> {
		// First: the core may kill the engine while the session is still being disposed.
		await this.endMcp();
		await this.#session.dispose();
	}

	#say(frame: SayFrame): void {
		this.#says++;
		const text = frame.notes === undefined ? frame.text : `${frame.notes}\n\n${frame.text}`;
		if (this.#turn.phase === "running") {
			// A held turn takes in nothing: its lines are what the core reopens.
			if (this.#turn.hold === "reached" || this.#turn.hold === "sent") return;
			const id = this.#turn.id;
			const queued = (
				frame.when === "now"
					? this.#session.steer(text, frame.images, { keepBytes: true })
					: this.#session.followUp(text, frame.images)
			)
				.catch(error => this.#failed(id, error))
				.finally(() => this.#queuing.delete(queued));
			this.#queuing.add(queued);
			return;
		}
		const id = this.#start();
		this.#session.prompt(text, { images: frame.images }).catch(error => this.#failed(id, error));
	}

	/**
	 * Every `retry` is answered by a `settled` that counts it, so the core never waits for one that is not coming:
	 * during a turn that turn's own, and with nothing to run again a failed one at once.
	 */
	#retry(frame: RetryFrame): void {
		this.#says++;
		// Read at every request: the session keeps its images and sends a line of text in place of each. It holds
		// for the session, so a turn that is running takes it too.
		if (frame.images === false) cfgImagesBlockImages.override(this.#session.settings, true);
		if (this.#turn.phase !== "idle") return;
		const failure = this.#failure;
		// Before the first turn of this process, what there is to run again is in the stored lines.
		const reopened = this.#turnCount === 0;
		const id = this.#start();
		const nothing = () => this.#failed(id, "there is no failed turn to run again", failure);
		if (!failure && !reopened) {
			nothing();
			return;
		}
		// A failed tool call is not run again: the model is asked again and nothing else.
		this.#session
			.retry({ replayTools: false })
			.then(async started => {
				// The session schedules the run, and says nothing when it skips it or it fails before it begins.
				if (started) await this.#session.waitForIdle();
				if (!this.#agentStarted) nothing();
			})
			// The failure to report stays the model call's, not what kept it from running again.
			.catch(error => {
				logger.error("lina: the retry did not run", { error: String(error) });
				nothing();
			});
	}

	/** Asked before each model request of the session's agent. */
	#gate(): { stop: true } | undefined {
		const turn = this.#turn;
		if (turn.phase !== "running" || !turn.hold) return undefined;
		if (turn.hold === "armed") {
			// The core ends a held engine, which would end the work too: ask again before the next request.
			if (this.#backgroundWork()) return undefined;
			turn.hold = "reached";
			// A queued follow-up would start a run of its own and enter the lines unanswered.
			this.#session.clearQueue();
		}
		return { stop: true };
	}

	/**
	 * A process a bash call of the session left running with `&` or `nohup`. Nothing else outlives a tool round
	 * here: background jobs are off under this entry, and a subagent ends with the call that started it.
	 */
	#backgroundWork(): boolean {
		const id = this.#session.sessionManager.getSessionId();
		return listLeftoverProcesses(id, heldShellProcesses(id), []).length > 0;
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
		this.#turn = { phase: "running", id };
		this.#agentStarted = false;
		this.#lastAnswer = undefined;
		this.#failure = undefined;
		return id;
	}

	/** A second `stop` while one is in progress drops the says held since the first. */
	#stop(): void {
		if (this.#turn.phase === "idle") return;
		if (this.#turn.phase === "stopping") {
			this.#says += this.#turn.held.length;
			this.#turn.held.length = 0;
			return;
		}
		const id = this.#turn.id;
		this.#turn = { phase: "stopping", id, held: [] };
		void this.#abort(id);
	}

	async #abort(id: number): Promise<void> {
		this.#results.cancelAll(new Error("stopped"));
		this.#verdicts.cancelAll(new Error("stopped"));
		this.#masks.cancelAll(new Error("stopped"));
		// A say queued after the clear would run as a turn of its own once the abort is out. With none on its way the
		// abort goes out at once.
		if (this.#queuing.size > 0) await Promise.all(this.#queuing);
		this.#session.clearQueue();
		await this.#session.abort();
		await this.#settle.check();
		// A turn that stopped before the agent started has no run to end.
		this.#settled(id);
	}

	#onEvent(event: AgentSessionEvent): void {
		this.#settle.observe(event);
		switch (event.type) {
			case "agent_start":
				this.#agentStarted = true;
				return;
			case "message_update":
				this.#streamed(event.assistantMessageEvent);
				return;
			case "message_end":
				if (event.message.role === "assistant") this.#answered(event.message);
				return;
			case "tool_execution_end":
				if (event.isError) return;
				if (event.toolName === "read") this.#read(event.toolName, event.toolCallId, event.result);
				else if (event.toolName === "web_search") this.#searched(event.toolName, event.toolCallId, event.result);
				else this.#mcpRead(event.toolName, event.toolCallId, event.result);
				return;
		}
	}

	#streamed(event: AssistantMessageEvent): void {
		if (event.type !== "text_start" && event.type !== "text_delta" && event.type !== "toolcall_delta") return;
		const { timestamp } = event.partial;
		if (this.#streaming?.answer !== timestamp) this.#streaming = { answer: timestamp, textParts: 0 };
		const streaming = this.#streaming;
		const answer = String(timestamp);
		if (event.type === "text_start") {
			// The core joins a line's text parts with a newline, so the pieces of an answer add up to its text.
			if (streaming.textParts++ > 0) this.#send({ type: "piece", answer, text: "\n" });
			return;
		}
		streaming.firstTokenMs ??= nonNegativeMs(Date.now() - timestamp);
		if (event.type === "text_delta") this.#send({ type: "piece", answer, text: event.delta });
	}

	/** Every model call that ends is a usage row for the core, one that failed or was stopped too. */
	#answered(message: AssistantMessage): void {
		this.#lastAnswer = message;
		const streaming = this.#streaming;
		this.#streaming = undefined;
		const firstTokenMs = streaming && streaming.answer === message.timestamp ? streaming.firstTokenMs : undefined;
		const { usage } = message;
		this.#send({
			type: "usage",
			model: message.model,
			input: usage.input,
			output: usage.output,
			cache_read: usage.cacheRead,
			cache_write: usage.cacheWrite,
			...(usage.cost.total > 0 ? { cost: usage.cost.total } : {}),
			started_at: message.timestamp,
			duration_ms: nonNegativeMs(Date.now() - message.timestamp),
			...(firstTokenMs === undefined ? {} : { first_token_ms: firstTokenMs }),
			failed: message.stopReason === "error",
		});
	}

	/** One frame for each file or page the call read, with the text the tool held then: nothing is read again. */
	#read(tool: string, call: string, result: { details?: WithReadOriginals } | undefined): void {
		const details = result?.details;
		for (const { kind, source, text } of details?.[kReadOriginals] ?? []) {
			// An empty file, and a page that could not be fetched, have no passage to keep.
			if (text !== "") this.#sendRead(tool, call, kind, source, text);
		}
		// The session holds these details for as long as it runs, and the text is sent.
		delete details?.[kReadOriginals];
	}

	/** What an MCP server answered the call, when the tool is one of an MCP server's, as one frame. */
	#mcpRead(tool: string, call: string, result: { details?: WithMcpOriginal } | undefined): void {
		const original = result?.details?.[kMcpOriginal];
		if (!original) return;
		this.#sendRead(tool, call, original.kind, original.source, original.text);
		// The session holds these details for as long as it runs, and the text is sent.
		delete result?.details?.[kMcpOriginal];
	}

	/**
	 * What a search found, as the text the model reads, under the tool's name. A search whose every service failed
	 * answers with an error in its details and keeps nothing.
	 */
	#searched(
		tool: string,
		call: string,
		result: { content?: { type: string; text?: string }[]; details?: { error?: string } } | undefined,
	): void {
		if (result?.details?.error !== undefined) return;
		const texts = (result?.content ?? []).flatMap(part => (part.type === "text" && part.text ? [part.text] : []));
		const text = texts.join("\n");
		if (text !== "") this.#sendRead(tool, call, "tool_result", tool, text);
	}

	#sendRead(tool: string, call: string, kind: ReadFrame["kind"], source: string, text: string): void {
		// As the core stores a text, so a digest taken here is the one the core would take.
		const stored = text.replaceAll("\0", "\ufffd");
		const bytes = Buffer.byteLength(stored);
		// A page may be larger than a frame can carry.
		const body =
			bytes > WHOLE_LIMIT
				? { sha256: new Bun.CryptoHasher("sha256").update(stored).digest("hex"), bytes }
				: { text: stored };
		this.#send({ type: "read", tool, call, kind, source, ...body });
	}

	/** The watcher saw the session go quiet: that ends the open turn, if its own run has begun. */
	#agentSettled(): void {
		const turn = this.#turn;
		if (turn.phase === "idle" || !this.#agentStarted) return;
		// A held turn is not over: it has no `settled` unless the core stops it.
		if (turn.phase === "running" && (turn.hold === "reached" || turn.hold === "sent")) void this.#held(turn.id);
		else this.#settled(turn.id);
	}

	/** Ends turn `id` with its one `settled`; a continuation of an earlier turn finds it over and does nothing. */
	#settled(id: number): void {
		const turn = this.#turn;
		if (turn.phase === "idle" || turn.id !== id) return;
		this.#turn = { phase: "idle" };
		const says = this.#says;
		this.#says = 0;
		const answer = this.#lastAnswer;
		if (turn.phase === "stopping" || answer?.stopReason === "aborted") {
			this.#send({ type: "settled", says, outcome: "stopped" });
		} else if (answer?.stopReason === "error") {
			const message = answer.errorMessage ?? "the model call failed";
			const error: SettledError = { message };
			if (answer.errorStatus !== undefined) error.status = answer.errorStatus;
			const retryAfter = extractRetryHint(undefined, message);
			if (retryAfter !== undefined) error.retry_after_ms = retryAfterMs(retryAfter);
			if (this.#sentImages()) error.images = true;
			this.#failure = error;
			this.#send({ type: "settled", says, outcome: "failed", error });
		} else {
			this.#send({ type: "settled", says, outcome: "completed" });
		}
		if (turn.phase === "stopping") for (const held of turn.held) this.handle(held);
	}

	/** Whether a request made of the session now carries an image part. */
	#sentImages(): boolean {
		const model = this.#session.model;
		if (!model || !sendsImageInputOnWire(model) || cfgImagesBlockImages.get(this.#session.settings)) return false;
		return this.#session.messages.some(
			message =>
				"content" in message &&
				Array.isArray(message.content) &&
				message.content.some(part => part.type === "image"),
		);
	}

	/**
	 * A turn that could not start or go on, with no model answer to read the failure from. `again` is the failure a
	 * retry did not run, which is reported in place of `error`.
	 */
	#failed(id: number, error: unknown, again?: SettledError): void {
		// A stopping turn ends as stopped, whatever its call threw on the way down.
		if (this.#turn.phase !== "running" || this.#turn.id !== id) return;
		this.#turn = { phase: "idle" };
		const says = this.#says;
		this.#says = 0;
		const failed = again ?? { message: error instanceof Error ? error.message : String(error) };
		this.#failure = again;
		this.#send({ type: "settled", says, outcome: "failed", error: { ...failed, model_call: false } });
	}
}
