import { describe, expect, test } from "bun:test";
import type { AssistantMessage } from "@lina-agent-runtime/ai";
import type { SingleResult } from "../../packages/coding-agent/src/task/task-details";
import type { PartPlan } from "../../packages/coding-agent/src/task/types";
import type { EngineFrame } from "../frames";
import { Parts } from "../parts";

const SPOT = { call: "call-1", index: 0 };
const ROUTES = new Map([["code", { model: "code-model", fallback: "spare-model" }]]);

const failed = (status: number, code: string, wait?: number) =>
	({
		role: "assistant",
		content: [],
		stopReason: "error",
		errorStatus: status,
		errorCode: code,
		errorMessage: `the request failed${wait === undefined ? "" : ` retry-after-ms=${wait}`}`,
		usage: { input: 0, output: 0 },
	}) as unknown as AssistantMessage;
const answered = {
	role: "assistant",
	content: [{ type: "text", text: "done" }],
	stopReason: "stop",
	usage: { input: 1, output: 1 },
} as unknown as AssistantMessage;
const OVERLOADED = failed(529, "overloaded_error");
const NOT_SERVED = failed(404, "model_not_found");

/**
 * A tracker on a clock the test moves. `spend` is how long each request takes; `late` is how far a wait overruns.
 * `abort` makes a wait reject as a stop does.
 */
function tracker(budget: number, opts: { spend?: number; late?: number; abort?: AbortSignal } = {}) {
	let clock = 0;
	const slept: number[] = [],
		frames: EngineFrame[] = [];
	const parts = new Parts(ROUTES, "lead-model", undefined, id => id, frame => frames.push(frame), {
		budget,
		now: () => clock,
		sleep: async (ms, signal) => {
			slept.push(ms);
			signal?.throwIfAborted();
			clock += ms + (opts.late ?? 0);
		},
	});
	/** Runs the part to its end with `replies` in turn (the last answers every later request); the plans it started. */
	async function run(replies: AssistantMessage[]): Promise<Array<PartPlan | undefined>> {
		const plans: Array<PartPlan | undefined> = [parts.plan({ agent: "code", task: "Look A." }, SPOT)];
		for (let n = 0; ; n++) {
			const id = `sub-${n}`,
				reply = replies[Math.min(n, replies.length - 1)]!;
			parts.started(id, SPOT);
			clock += opts.spend ?? 0;
			parts.answered(id, reply);
			const result = {
				id,
				exitCode: reply.stopReason === "error" ? 1 : 0,
				aborted: false,
				output: "x",
			} as unknown as SingleResult;
			const next = await parts.settled(result, SPOT, opts.abort);
			if (next === undefined) return plans;
			plans.push(next);
		}
	}
	return { run, slept, frames, parts };
}
const models = (plans: Array<PartPlan | undefined>) => plans.map(p => p?.model);
const ended = (frames: EngineFrame[]) =>
	frames.filter(f => f.type === "subagent" && f.state !== "start").map(f => `${f.state} ${f.model}`);

describe("a part's tries and its fallback: four requests at most", () => {
	test("three overloads move the part once, and the fallback gets one try: four requests in all", async () => {
		const t = tracker(0);
		const plans = await t.run([OVERLOADED]);
		expect(models(plans)).toEqual(["code-model", "code-model", "code-model", "spare-model"]);
		expect(t.frames.filter(f => f.type === "retry")).toHaveLength(1);
		expect(ended(t.frames).at(-1)).toBe("failed spare-model");
	});

	test("an overload (503) is tried again on the same model", async () => {
		const t = tracker(0);
		const plans = await t.run([failed(503, "server_error"), answered]);
		expect(models(plans)).toEqual(["code-model", "code-model"]);
		expect(ended(t.frames)).toEqual(["end code-model"]);
	});

	test("a wait of exactly 60 s is waited out on the same model", async () => {
		const t = tracker(0);
		const plans = await t.run([failed(503, "server_error", 60_000), answered]);
		expect(models(plans)).toEqual(["code-model", "code-model"]);
		expect(t.slept).toEqual([60_000]);
	});

	test("a wait over 60 s is not waited: the part moves to the fallback at once, and only once", async () => {
		const t = tracker(0);
		const plans = await t.run([failed(503, "server_error", 60_001)]);
		expect(models(plans)).toEqual(["code-model", "spare-model"]);
		expect(t.slept).toEqual([]);
	});

	test("with no budget a try starts with no cap of its own", async () => {
		const t = tracker(0);
		const plans = await t.run([OVERLOADED, answered]);
		expect(plans[1]?.maxRuntimeMs).toBeUndefined();
	});
});

describe("one time budget from the part's first start", () => {
	test("every try and the fallback get what is left, never a fresh budget", async () => {
		const t = tracker(100_000, { spend: 10_000 });
		const plans = await t.run([OVERLOADED, OVERLOADED, OVERLOADED, answered]);
		expect(models(plans)).toEqual(["code-model", "code-model", "code-model", "spare-model"]);
		const left = plans.slice(1).map(p => p!.maxRuntimeMs!);
		const spent = (n: number) => n * 10_000 + t.slept.slice(0, n).reduce((a, b) => a + b, 0);
		expect(left).toEqual([100_000 - spent(1), 100_000 - spent(2), 100_000 - spent(3)].map(Math.ceil));
		expect(left[0]! > left[1]! && left[1]! > left[2]!).toBe(true);
	});

	test("a wait as long as what is left sends no further request", async () => {
		const t = tracker(10_000, { spend: 9_000 });
		const plans = await t.run([failed(503, "server_error", 1_000)]);
		expect(models(plans)).toEqual(["code-model"]);
		expect(t.slept).toEqual([]);
		expect(ended(t.frames)).toEqual(["failed code-model"]);
	});

	test("a wait longer than what is left sends no further request and no fallback", async () => {
		const t = tracker(10_000, { spend: 9_000 });
		const plans = await t.run([failed(503, "server_error", 5_000)]);
		expect(models(plans)).toEqual(["code-model"]);
		expect(t.frames.filter(f => f.type === "retry")).toEqual([]);
	});

	test("a budget that ends during the wait sends no further request", async () => {
		const t = tracker(3_000, { late: 5_000 });
		const plans = await t.run([failed(503, "server_error", 1_000)]);
		expect(models(plans)).toEqual(["code-model"]);
		expect(t.slept).toEqual([1_000]);
		expect(ended(t.frames)).toEqual(["failed code-model"]);
	});

	test("a budget that ends just before the fallback sends no request to it", async () => {
		const t = tracker(1_000, { spend: 1_000 });
		const plans = await t.run([NOT_SERVED]);
		expect(models(plans)).toEqual(["code-model"]);
		expect(t.frames.filter(f => f.type === "retry")).toEqual([]);
		expect(ended(t.frames)).toEqual(["failed code-model"]);
	});

	test("a stop during the wait wins over the budget: no further request, and the part ends failed", async () => {
		const stop = new AbortController();
		stop.abort(new Error("stopped"));
		const t = tracker(0, { abort: stop.signal });
		await expect(t.run([failed(503, "server_error")])).rejects.toThrow("stopped");
		expect(await t.parts.settled(undefined, SPOT)).toBeUndefined();
		expect(ended(t.frames)).toEqual(["failed code-model"]);
	});
});

describe("a part's own progress (lina#1660)", () => {
	test("each answer of a running part is a progress frame of its id, and a failed request is none", async () => {
		const t = tracker(0);
		await t.run([OVERLOADED, answered]);
		const progress = t.frames.filter(f => f.type === "subagent_progress");
		expect(progress).toEqual([{ type: "subagent_progress", id: "sub-0", tokens: 2 }]);
	});

	test("a part with a time budget says when it ends", async () => {
		const t = tracker(60_000, { spend: 1_000 });
		const before = Date.now();
		await t.run([answered]);
		const [frame] = t.frames.filter(f => f.type === "subagent_progress");
		expect(frame?.type === "subagent_progress" && frame.until).toBeGreaterThanOrEqual(Math.floor((before + 59_000) / 1000));
		expect(frame?.type === "subagent_progress" && frame.until).toBeLessThanOrEqual(Math.ceil((Date.now() + 59_000) / 1000));
	});

	test("a declared command holds the part until it ends, whatever else of the part finishes beside it", () => {
		const t = tracker(0);
		t.parts.plan({ agent: "code", task: "Look A." }, SPOT);
		t.parts.started("sub-0", SPOT);
		t.parts.declared("sub-0", "build", 3_600);
		t.parts.progressed("sub-0", "read");
		t.parts.progressed("sub-0", "build");
		const held = t.frames.filter(f => f.type === "subagent_progress").map(f => f.until !== undefined);
		expect(held).toEqual([true, true, false]);
	});
});
