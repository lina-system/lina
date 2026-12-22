/** Deterministic turn-accounting race tests for `settled`, `say`, `stop`, and `retry`. */
import { describe, expect, test } from "bun:test";
import type { AgentSession, AgentSessionEvent } from "../../packages/coding-agent/src/session/agent-session";
import type { EngineFrame, MaskedFrame, SayFrame, ToolResultFrame, VerdictFrame } from "../frames";
import { Engine } from "../host";
import { Replies } from "../host-tools";
import { SubagentGate } from "../subagents";

type Listener = (event: AgentSessionEvent) => void;
const say = (text: string): SayFrame => ({ type: "say", text, when: "now" });

class ScriptedSession {
	readonly prompted: string[] = [];
	readonly following: string[] = [];
	readonly steers: Array<PromiseWithResolvers<void>> = [];
	async joinActiveTurn(): Promise<boolean> { return this.isRunActive; }
	steer(_text: string): Promise<void> { const c = Promise.withResolvers<void>(); this.steers.push(c); return c.promise; }
	async followUp(text: string): Promise<void> { this.following.push(text); }
	readonly accepted: Array<boolean | undefined> = [];
	readonly prompts: Array<PromiseWithResolvers<boolean>> = [];
	readonly aborts: Array<PromiseWithResolvers<void>> = [];
	isRunActive = false;
	readonly isStreaming = false;
	readonly hasAdmittedSubmission = false;
	readonly queuedMessageCount = 0;
	readonly #listeners: Listener[] = [];
	readonly agent = { addBeforeModelCall: () => () => {} };
	retries = false;

	subscribe(l: Listener): () => void { this.#listeners.push(l); return () => {}; }
	prompt(text: string, options?: { acceptTerminalEmptyStop?: boolean }): Promise<boolean> { this.prompted.push(text); this.accepted.push(options?.acceptTerminalEmptyStop); const c = Promise.withResolvers<boolean>(); this.prompts.push(c); return c.promise; }
	async retry(options?: { acceptTerminalEmptyStop?: boolean }): Promise<boolean> { this.accepted.push(options?.acceptTerminalEmptyStop); return this.retries; }
	async waitForIdle(): Promise<void> {}
	abort(): Promise<void> { const c = Promise.withResolvers<void>(); this.aborts.push(c); return c.promise; }
	clearQueue(): void {}
	async dispose(): Promise<void> {}
	#emit(event: object): void { for (const l of this.#listeners) l(event as AgentSessionEvent); }
	startRun(): void { this.isRunActive = true; this.#emit({ type: "agent_start" }); }
	endRun(stopReason: "stop" | "aborted" | "error"): void {
		const usage = { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, cost: { total: 0 } };
		const failure = stopReason === "error" ? { errorMessage: "503 busy", errorStatus: 503 } : {};
		this.#emit({ type: "message_end", message: { role: "assistant", stopReason, model: "m", usage, ...failure } });
		this.isRunActive = false;
		this.#emit({ type: "agent_end" });
	}
}

function setup() {
	const session = new ScriptedSession();
	const frames: EngineFrame[] = [];
	const engine = new Engine(session as unknown as AgentSession, new Replies<ToolResultFrame>("c"), new Replies<VerdictFrame>("a"), new Replies<MaskedFrame>("m"),
		new SubagentGate({ depth: 1, at_once: 4, answers: 30, turn_requests: 120 }), f => frames.push(f));
	const settled = () => frames.filter(f => f.type === "settled");
	const until = async (done: () => boolean) => { while (!done()) await Bun.sleep(1); };
	return { session, engine, frames, settled, until };
}

describe("one settled for each turn, whatever order the frames and the awaits come in", () => {
	test("a worker note after settlement starts the next turn and carries its receipt", async () => {
		const { session, engine, frames, settled, until } = setup();
		engine.handle(say("first"));
		session.startRun();
		session.endRun("stop");
		await until(() => settled().length === 1);
		engine.handle({ type: "note", note_id: "n", text: "check the appendix" });
		await until(() => session.following.length === 1);
		session.startRun();
		session.endRun("stop");
		await until(() => settled().length === 2);
		expect(session.following).toEqual(["check the appendix"]);
		expect(frames.filter(f => f.type === "noted")).toEqual([{ type: "noted", note_id: "n", outcome: "queued" }]);
		expect(settled()[1]).toEqual({ type: "settled", says: 1, outcome: "completed" });
	});
	test("a say with ack emits steered only after session.steer queues it, or when stop drops it", async () => {
		const { session, engine, frames, until } = setup();
		engine.handle(say("first"));
		session.startRun();
		engine.handle({ ...say("second"), ack: "ack-1" });
		await until(() => session.steers.length === 1);
		expect(frames.filter(f => f.type === "steered")).toEqual([]);
		session.steers[0]!.resolve();
		await until(() => frames.some(f => f.type === "steered"));
		expect(frames.filter(f => f.type === "steered")).toEqual([{ type: "steered", ack: "ack-1" }]);

		engine.handle({ type: "stop" });
		engine.handle({ ...say("dropped"), ack: "ack-2" });
		engine.handle({ type: "stop" });
		expect(frames.filter(f => f.type === "steered")).toEqual([
			{ type: "steered", ack: "ack-1" },
			{ type: "steered", ack: "ack-2" },
		]);
	});

	test("only a say that may end empty lets its turn end on an empty stop", async () => {
		const { session, engine, settled, until } = setup();
		engine.handle({ ...say("first"), may_end_empty: true });
		session.startRun();
		session.endRun("stop");
		await until(() => settled().length === 1);
		engine.handle(say("second"));
		expect(session.accepted).toEqual([true, undefined]);
	});

	test("a retry that may end empty passes that on, and a plain retry does not", async () => {
		const { session, engine, settled, until } = setup();
		session.retries = true;
		engine.handle({ type: "retry", may_end_empty: true });
		await until(() => settled().length === 1);
		engine.handle({ type: "retry" });
		await until(() => settled().length === 2);
		expect(session.accepted).toEqual([true, undefined]);
	});

	test("stop, say, stop in one write settles once, drops the say, and a later say runs", async () => {
		const { session, engine, settled, until } = setup();
		engine.handle(say("first"));
		session.startRun();
		engine.handle({ type: "stop" });
		engine.handle(say("dropped"));
		engine.handle({ type: "stop" });
		session.aborts[0]!.resolve();
		session.endRun("aborted");
		await until(() => settled().length === 1);
		engine.handle(say("later"));
		session.startRun();
		session.endRun("stop");
		await until(() => settled().length === 2);
		expect(settled()).toEqual([{ type: "settled", says: 2, outcome: "stopped" }, { type: "settled", says: 1, outcome: "completed" }]);
		expect(session.prompted).toEqual(["first", "later"]);
		expect(session.aborts).toHaveLength(1);
	});

	test("a prompt of a stopped turn that fails late does not settle the turn that follows", async () => {
		const { session, engine, settled, until } = setup();
		engine.handle(say("first"));
		engine.handle({ type: "stop" });
		session.aborts[0]!.resolve();
		await until(() => settled().length === 1);
		engine.handle(say("second"));
		session.prompts[0]!.reject(new Error("the first prompt failed late"));
		await Bun.sleep(5);
		session.startRun();
		session.endRun("stop");
		await until(() => settled().length === 2);
		expect(settled()).toEqual([{ type: "settled", says: 1, outcome: "stopped" }, { type: "settled", says: 1, outcome: "completed" }]);
	});
});

describe("a failure that is not a model call's says so, and a retry that runs nothing keeps the first cause", () => {
	test("a prompt that rejects settles failed with no model call", async () => {
		const { session, engine, settled, until } = setup();
		engine.handle(say("first"));
		session.prompts[0]!.reject(new Error("no key for the model"));
		await until(() => settled().length === 1);
		expect(settled()[0]).toEqual({ type: "settled", says: 1, outcome: "failed", error: { message: "no key for the model", model_call: false } });
	});

	test.each([["refuses", false], ["schedules a run that never begins", true]] as const)(
		"a retry the session %s settles with the failure it was to run again",
		async (_name, retries) => {
			const { session, engine, settled, until } = setup();
			session.retries = retries;
			engine.handle(say("first"));
			session.startRun();
			session.endRun("error");
			await until(() => settled().length === 1);
			engine.handle({ type: "retry" });
			await until(() => settled().length === 2);
			expect(settled()[1]).toEqual({ type: "settled", says: 1, outcome: "failed", error: { message: "503 busy", status: 503, model_call: false } });
		},
		5_000,
	);
});
