/**
 * One session driven by frames: built from `open` with the SDK, taking its prompt, tools and
 * models from the frame and nothing from the home folder. Events of the session leave as frames.
 */
import * as path from "node:path";
import { type Api, type AssistantMessage, AuthStorage } from "@oh-my-pi/pi-ai";
import { extractRetryHint } from "@oh-my-pi/pi-utils";
import { ModelRegistry } from "../packages/coding-agent/src/config/model-registry";
import { setCommandConfigValuesEnabled } from "../packages/coding-agent/src/config/resolve-config-value";
import { Settings } from "../packages/coding-agent/src/config/settings";
import { RpcSessionSettleWatcher } from "../packages/coding-agent/src/modes/rpc/rpc-session-settle";
import { createAgentSession } from "../packages/coding-agent/src/sdk";
import type { AgentSession, AgentSessionEvent } from "../packages/coding-agent/src/session/agent-session";
import { SessionManager } from "../packages/coding-agent/src/session/session-manager";
import {
	type CoreFrame,
	FrameError,
	type OpenFrame,
	type SayFrame,
	sendFrame,
	type SettledError,
	type ToolResultFrame,
	type VerdictFrame,
} from "./frames";
import { createAskExtension, createHostTools, Replies } from "./host-tools";
import { FrameSessionStorage } from "./session-lines";

/** The longest a timer can wait: a verdict waits for a person, not for the 30 s default budget. */
const NO_HANDLER_TIMEOUT_MS = 2 ** 31 - 1;

type FollowingFrame = Exclude<CoreFrame, { type: "open" }>;

export class Engine {
	readonly #session: AgentSession;
	readonly #results: Replies<ToolResultFrame>;
	readonly #verdicts: Replies<VerdictFrame>;
	readonly #settle: RpcSessionSettleWatcher;
	#turnOpen = false;
	#stopRequested = false;
	/** `say` frames read since the last `settled`; the core counts them to know when it is idle. */
	#says = 0;
	/** Says read after a `stop` and before its `settled`: they belong to the next turn. */
	#heldSays: SayFrame[] = [];
	#stopping = false;
	#lastAnswer: AssistantMessage | undefined;
	/** Arguments of the tool calls running, since `tool_execution_end` does not repeat them. */
	#toolArgs = new Map<string, unknown>();

	constructor(session: AgentSession, results: Replies<ToolResultFrame>, verdicts: Replies<VerdictFrame>) {
		this.#session = session;
		this.#results = results;
		this.#verdicts = verdicts;
		this.#settle = new RpcSessionSettleWatcher(session, () => this.#settled());
		session.subscribe(event => this.#onEvent(event));
	}

	static async start(open: OpenFrame, agentDir: string): Promise<Engine> {
		// A key such as `!cmd` would run a command; keys here are values the core sent.
		setCommandConfigValuesEnabled(false);
		const settings = Settings.isolated({
			"extensionHandlers.toolCallTimeoutMs": NO_HANDLER_TIMEOUT_MS,
			// The core owns retries: it reads the wait from `settled` and decides.
			"retry.enabled": false,
			"eval.py": false,
			"eval.js": false,
		});
		const authStorage = await AuthStorage.create(path.join(agentDir, "agent.db"));
		const modelRegistry = new ModelRegistry(authStorage, path.join(agentDir, "models.yml"), {
			ignoreLocalModelConfig: true,
			settings,
			cacheDbPath: path.join(agentDir, "models.db"),
		});
		open.models.forEach((spec, index) => {
			const provider = `lina-${index}`;
			// Models without a key are reached keyless, like a local gateway.
			authStorage.keys.setRuntime(provider, spec.api_key ?? "N/A");
			modelRegistry.registerProvider(provider, {
				baseUrl: spec.base_url,
				apiKey: spec.api_key ?? "N/A",
				api: spec.api as Api,
				models: [
					{
						id: spec.id,
						name: spec.id,
						reasoning: spec.reasoning,
						input: ["text"],
						cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
						contextWindow: spec.context_window,
						maxTokens: spec.max_output,
					},
				],
			});
		});
		const index = open.models.findIndex(spec => spec.id === open.model);
		const model = index < 0 ? undefined : modelRegistry.find(`lina-${index}`, open.model);
		if (!model) throw new FrameError("failed", `open.model "${open.model}" is not in open.models`);

		const results = new Replies<ToolResultFrame>("c");
		const verdicts = new Replies<VerdictFrame>("a");
		const hostTools = createHostTools(open.tools, results);
		const cwd = process.cwd();
		const { session } = await createAgentSession({
			cwd,
			agentDir,
			settings,
			authStorage,
			modelRegistry,
			model,
			systemPrompt: open.system_prompt,
			customTools: hostTools,
			extensions: [createAskExtension(new Set(open.tools.map(tool => tool.name)), verdicts)],
			sessionManager: SessionManager.create(cwd, path.join(agentDir, "sessions"), new FrameSessionStorage()),
			disableExtensionDiscovery: true,
			noContextFiles: true,
			skills: [],
			rules: [],
			promptTemplates: [],
			slashCommands: [],
			enableMCP: false,
			enableLsp: false,
			hasUI: false,
			autoTitle: false,
			noDateCwdReminder: true,
		});
		return new Engine(session, results, verdicts);
	}

	handle(frame: FollowingFrame): void {
		switch (frame.type) {
			case "say":
				if (this.#stopping) this.#heldSays.push(frame);
				else this.#say(frame.text, frame.when);
				return;
			case "stop":
				void this.#stop();
				return;
			case "tool_result":
				this.#results.deliver(frame.id, frame);
				return;
			case "verdict":
				this.#verdicts.deliver(frame.id, frame);
				return;
		}
	}

	async close(): Promise<void> {
		await this.#session.dispose();
	}

	#say(text: string, when: "now" | "after"): void {
		this.#says++;
		if (this.#turnOpen) {
			const queued = when === "now" ? this.#session.steer(text) : this.#session.followUp(text);
			queued.catch(error => this.#failed(error));
			return;
		}
		this.#turnOpen = true;
		this.#stopRequested = false;
		this.#lastAnswer = undefined;
		this.#session.prompt(text).catch(error => this.#failed(error));
	}

	async #stop(): Promise<void> {
		if (!this.#turnOpen) return;
		this.#stopping = true;
		this.#stopRequested = true;
		this.#results.cancelAll(new Error("stopped"));
		this.#verdicts.cancelAll(new Error("stopped"));
		this.#session.clearQueue();
		await this.#session.abort();
		await this.#settle.check();
		// A turn that stopped before the agent started has no run to end.
		if (this.#turnOpen) this.#settled();
		this.#stopping = false;
		for (const held of this.#heldSays.splice(0)) this.#say(held.text, held.when);
	}

	#onEvent(event: AgentSessionEvent): void {
		this.#settle.observe(event);
		switch (event.type) {
			case "message_update":
				if (event.assistantMessageEvent.type === "text_delta") {
					sendFrame({ type: "piece", text: event.assistantMessageEvent.delta });
				}
				return;
			case "message_end":
				if (event.message.role === "assistant") this.#answered(event.message);
				return;
			case "tool_execution_start":
				if (event.toolName === "read") this.#toolArgs.set(event.toolCallId, event.args);
				return;
			case "tool_execution_end": {
				const args = this.#toolArgs.get(event.toolCallId);
				this.#toolArgs.delete(event.toolCallId);
				if (event.toolName === "read" && !event.isError) this.#read(event.toolName, args);
				return;
			}
		}
	}

	#answered(message: AssistantMessage): void {
		this.#lastAnswer = message;
		if (message.stopReason === "error" || message.stopReason === "aborted") return;
		const { usage } = message;
		sendFrame({
			type: "usage",
			model: message.model,
			input: usage.input,
			output: usage.output,
			cache_read: usage.cacheRead,
			cache_write: usage.cacheWrite,
			...(usage.cost.total > 0 ? { cost: usage.cost.total } : {}),
		});
	}

	#read(tool: string, args: unknown): void {
		const source = (args as { path?: unknown } | undefined)?.path;
		if (typeof source === "string") sendFrame({ type: "read", tool, source });
	}

	#settled(): void {
		if (!this.#turnOpen) return;
		this.#turnOpen = false;
		const says = this.#takeSays();
		const answer = this.#lastAnswer;
		if (this.#stopRequested || answer?.stopReason === "aborted") {
			sendFrame({ type: "settled", says, outcome: "stopped" });
		} else if (answer?.stopReason === "error") {
			const message = answer.errorMessage ?? "the model call failed";
			const error: SettledError = { message };
			if (answer.errorStatus !== undefined) error.status = answer.errorStatus;
			const retryAfter = extractRetryHint(undefined, message);
			if (retryAfter !== undefined) error.retry_after_ms = retryAfter;
			sendFrame({ type: "settled", says, outcome: "failed", error });
		} else {
			sendFrame({ type: "settled", says, outcome: "completed" });
		}
	}

	#takeSays(): number {
		const says = this.#says;
		this.#says = 0;
		return says;
	}

	/** A turn that could not start or go on, with no model answer to read the failure from. */
	#failed(error: unknown): void {
		if (!this.#turnOpen) return;
		this.#turnOpen = false;
		sendFrame({
			type: "settled",
			says: this.#takeSays(),
			outcome: "failed",
			error: { message: error instanceof Error ? error.message : String(error) },
		});
	}
}
