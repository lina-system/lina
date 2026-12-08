/**
 * The turn accounting of the engine (docs/core/engine.md, `settled`, `say`, `stop`), driven in
 * process with a session whose runs end when the test says so. Races between a stop, the says
 * behind it and a late failure are decided here by order, not by timing. What the core observes if
 * they break: a second `settled`, a `settled` that counts a turn that still runs, or a say that
 * reaches the model after a stop dropped it.
 */
import { describe, expect, test } from "bun:test";
import type { AgentSession, AgentSessionEvent } from "../../packages/coding-agent/src/session/agent-session";
import type { EngineFrame, MaskedFrame, SayFrame, ToolResultFrame, VerdictFrame } from "../frames";
import { Engine } from "../host";
import { Replies } from "../host-tools";

type Listener = (event: AgentSessionEvent) => void;

/** The part of a session the engine uses; each `prompt` and `abort` waits for the test. */
class ScriptedSession {
	readonly prompted: string[] = [];
	readonly prompts: Array<PromiseWithResolvers<boolean>> = [];
	readonly aborts: Array<PromiseWithResolvers<void>> = [];
	isRunActive = false;
	readonly isStreaming = false;
	readonly hasAdmittedSubmission = false;
	readonly queuedMessageCount = 0;
	readonly #listeners: Listener[] = [];
	/** The engine installs its hold gate here; these runs make no model request. */
	readonly agent = { addBeforeModelCall: () => () => {} };

	subscribe(listener: Listener): () => void {
		this.#listeners.push(listener);
		return () => {};
	}

	prompt(text: string): Promise<boolean> {
		this.prompted.push(text);
		const call = Promise.withResolvers<boolean>();
		this.prompts.push(call);
		return call.promise;
	}

	/** What `retry` answers; a run it says it scheduled never begins. */
	retries = false;

	async retry(): Promise<boolean> {
		return this.retries;
	}

	async waitForIdle(): Promise<void> {}

	abort(): Promise<void> {
		const call = Promise.withResolvers<void>();
		this.aborts.push(call);
		return call.promise;
	}

	clearQueue(): void {}
	async dispose(): Promise<void> {}

	#emit(event: object): void {
		for (const listener of this.#listeners) listener(event as AgentSessionEvent);
	}

	startRun(): void {
		this.isRunActive = true;
		this.#emit({ type: "agent_start" });
	}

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
	const engine = new Engine(
		session as unknown as AgentSession,
		new Replies<ToolResultFrame>("c"),
		new Replies<VerdictFrame>("a"),
		new Replies<MaskedFrame>("m"),
		frame => frames.push(frame),
	);
	const settled = () => frames.filter(frame => frame.type === "settled");
	const until = async (done: () => boolean) => {
		while (!done()) await Bun.sleep(1);
	};
	return { session, engine, settled, until };
}

function say(text: string): SayFrame {
	return { type: "say", text, when: "now" };
}

describe("one settled for each turn, whatever order the frames and the awaits come in", () => {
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

		expect(settled()).toEqual([
			{ type: "settled", says: 2, outcome: "stopped" },
			{ type: "settled", says: 1, outcome: "completed" },
		]);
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

		expect(settled()).toEqual([
			{ type: "settled", says: 1, outcome: "stopped" },
			{ type: "settled", says: 1, outcome: "completed" },
		]);
	});
});

describe("a failure that is not a model call's says so, and a retry that runs nothing keeps the first cause", () => {
	test("a prompt that rejects settles failed with no model call", async () => {
		const { session, engine, settled, until } = setup();
		engine.handle(say("first"));
		session.prompts[0]!.reject(new Error("no key for the model"));
		await until(() => settled().length === 1);

		expect(settled()[0]).toEqual({
			type: "settled",
			says: 1,
			outcome: "failed",
			error: { message: "no key for the model", model_call: false },
		});
	});

	for (const [name, retries] of [
		["refuses", false],
		["schedules a run that never begins", true],
	] as const) {
		test(`a retry the session ${name} settles with the failure it was to run again`, async () => {
			const { session, engine, settled, until } = setup();
			session.retries = retries;
			engine.handle(say("first"));
			session.startRun();
			session.endRun("error");
			await until(() => settled().length === 1);

			engine.handle({ type: "retry" });
			await until(() => settled().length === 2);

			expect(settled()[1]).toEqual({
				type: "settled",
				says: 1,
				outcome: "failed",
				error: { message: "503 busy", status: 503, model_call: false },
			});
		}, 5_000);
	}
});
