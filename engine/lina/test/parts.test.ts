import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { parseCoreFrame } from "../frames";
import {
	call,
	type EngineProcess,
	type Frame,
	makeLayout,
	modelSpec,
	say,
	SUBAGENT_LIMITS,
	textOf,
	useHarness,
} from "./engine-process";
import type { ChatBody, ScriptedReply } from "./recorder";

const h = useHarness();
const ROOT = "You are the build helper.";
const systemText = (b: ChatBody) =>
	b.messages
		.filter(m => m.role === "system" || m.role === "developer")
		.map(m => textOf(m.content))
		.join("\n\n");
const isLead = (b: ChatBody) => systemText(b) === ROOT;
const assignment = (b: ChatBody) =>
	b.messages
		.filter(m => m.role === "user")
		.map(m => textOf(m.content))
		.join("\n");
const workerBodies = () => h.recorder.chatBodies.filter(b => !isLead(b));
const of = (name: string) => workerBodies().filter(b => assignment(b).includes(`Look ${name}.`));
const asked = (name: string) => of(name).map(b => b.model);
const toolTexts = (b: ChatBody) => b.messages.filter(m => m.role === "tool").map(m => textOf(m.content));
const lastResult = () => toolTexts(h.recorder.chatBodies.filter(isLead).at(-1)!).at(-1)!;
/** The run ids of the results the lead holds, in the order the results appear in its request. */
const runs = (b: ChatBody) =>
	[
		...toolTexts(b)
			.join("\n")
			.matchAll(/<task-result id="([^"]+)"/g),
	].map(m => m[1]!);

const worker = (name: string, route?: { model: string; fallback?: string }) => ({
	name,
	description: `Does ${name} work.`,
	prompt: `You do ${name} work.`,
	...(route && { route }),
});
const AGENTS = [
	worker("code", { model: "code-model", fallback: "spare-model" }),
	worker("research", { model: "research-model" }),
	worker("browser", { model: "browser-model", fallback: "spare-model" }),
	worker("checker"),
];
const MODELS = ["lead-model", "code-model", "research-model", "browser-model", "spare-model"];
const HIGH = "done: looked at the notes\nproof: `make test` printed 12 passed\nconfidence: high, the run is shown";
const LOW = "done: looked at the notes\nproof: none\nconfidence: low, no test was run";
const error = (status: number, code: string, message = "the request failed"): ScriptedReply => ({
	status,
	body: JSON.stringify({ error: { message, type: "invalid_request_error", code } }),
});
// This fixture is synthetic. We have no recorded gateway response for a missing model.
const NOT_SERVED = error(404, "model_not_found", "The model does not exist or you do not have access to it.");

const parts = (...items: Array<[agent: string, name: string]>) =>
	call("task", {
		context: "Check the build.",
		tasks: items.map(([agent, name]) => ({ agent, name, task: `Look ${name}.`, solutionSpace: "one look" })),
	});
const again = (...items: Array<[run: string, wrong: string]>) =>
	call("task", {
		context: "Check the build.",
		tasks: items.map(([run, wrong]) => ({ again: run, task: wrong, solutionSpace: "one look" })),
	});

function play(steps: Array<(body: ChatBody) => ScriptedReply>, workers: (body: ChatBody) => ScriptedReply) {
	let step = 0;
	h.recorder.otherwise(body => (isLead(body) ? (steps[step++]?.(body) ?? { text: "Done." }) : workers(body)));
}

async function opened(extra: Record<string, unknown> = {}): Promise<EngineProcess> {
	return h.open(await makeLayout(), {
		models: MODELS.map(id => modelSpec(h.recorder, { id })),
		model: "lead-model",
		agents: AGENTS,
		worker_activity: true,
		...extra,
	});
}

async function turn(engine: EngineProcess) {
	engine.send(say("check the build"));
	return engine.driveTurn();
}

const activity = (engine: EngineProcess) => engine.seen.filter(f => f.type === "subagent" || f.type === "retry");
const line = (f: Frame) =>
	f.type === "retry" ? `retry ${f.from} -> ${f.to} ${f.reason}` : `${f.agent} ${f.state} ${f.model}`;

describe("each kind of work asks its own model", () => {
	test("a part of each kind asks that kind's model, and every other agent asks the session's", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"], ["research", "B"], ["browser", "C"], ["checker", "D"], ["task", "E"])], () => ({
			text: HIGH,
		}));
		await turn(engine);
		expect(Object.fromEntries(["A", "B", "C", "D", "E"].map(name => [name, asked(name)]))).toEqual({
			A: ["code-model"],
			B: ["research-model"],
			C: ["browser-model"],
			D: ["lead-model"],
			E: ["lead-model"],
		});
		expect(h.recorder.chatBodies.filter(isLead).map(b => b.model)).toEqual(["lead-model", "lead-model"]);
		expect(activity(engine).map(line).sort()).toEqual([
			"browser end browser-model",
			"browser start browser-model",
			"checker end lead-model",
			"checker start lead-model",
			"code end code-model",
			"code start code-model",
			"research end research-model",
			"research start research-model",
			"task end lead-model",
			"task start lead-model",
		]);
		const ended = engine.framesOf("subagent").filter(f => f.state === "end");
		expect(ended.every(f => typeof f.tokens === "number" && f.tokens > 0)).toBe(true);
	}, 120_000);

	test("a route takes precedence over size and an unrouted agent still uses its size", async () => {
		const engine = await opened({
			subagents: { ...SUBAGENT_LIMITS, models: { S: { model: "research-model", reasoning_effort: "none" } } },
		});
		play(
			[
				() =>
					call("task", {
						context: "Check the build.",
						tasks: [
							{ agent: "code", name: "A", task: "Look A.", solutionSpace: "one look", size: "S" },
							{ agent: "checker", name: "B", task: "Look B.", solutionSpace: "one look", size: "S" },
						],
					}),
			],
			body => (body.model === "code-model" ? NOT_SERVED : { text: HIGH }),
		);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "spare-model"]);
		expect(asked("B")).toEqual(["research-model"]);
		expect(activity(engine).map(line)).toContain("checker end research-model");
	}, 120_000);

	test("a kind's worker keeps its role and is given the lead's tools", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], () => ({ text: HIGH }));
		await turn(engine);
		const [lead, sub] = [h.recorder.chatBodies[0]!, of("A")[0]!];
		expect(systemText(sub)).toContain("You do code work.");
		expect(JSON.stringify(sub.tools)).toBe(JSON.stringify(lead.tools));
	}, 120_000);
});

describe("a worker whose model is not served starts over once on the fallback", () => {
	test("the part runs on the fallback, its result is the part's, and the activity says the move before it happens", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], body => (body.model === "code-model" ? NOT_SERVED : { text: HIGH }));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "spare-model"]);
		expect(activity(engine).map(line)).toEqual([
			"code start code-model",
			"retry code-model -> spare-model unavailable",
			"code end spare-model",
		]);
		expect(new Set(activity(engine).map(f => f.id)).size).toBe(1);
		expect(lastResult()).toContain("12 passed");
		expect(lastResult()).toContain('status="completed"');
	}, 120_000);

	test("a fallback that is not served either ends the part as failed: one move, no third model", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], () => NOT_SERVED);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "spare-model"]);
		expect(activity(engine).map(line)).toEqual([
			"code start code-model",
			"retry code-model -> spare-model unavailable",
			"code failed spare-model",
		]);
	}, 120_000);

	test("a kind with no fallback ends the part as failed", async () => {
		const engine = await opened();
		play([() => parts(["research", "B"])], () => NOT_SERVED);
		await turn(engine);
		expect(asked("B")).toEqual(["research-model"]);
		expect(activity(engine).map(line)).toEqual(["research start research-model", "research failed research-model"]);
	}, 120_000);

	test.each([
		["a limit that names no wait", error(429, "rate_limit_exceeded")],
		["a refused sign-in", error(401, "invalid_api_key")],
		["forbidden access", error(403, "model_not_found")],
		[
			"a type without a code",
			{ status: 404, body: JSON.stringify({ error: { type: "model_not_found", message: "model_not_found" } }) },
		],
		["a 404 that names no model", error(404, "not_found")],
		["the code under another status", error(400, "model_not_found")],
		["a refusal of the content", error(400, "content_filter", "content_filter: the request was blocked")],
	] satisfies [string, ScriptedReply][])(
		"%s does not move the part: nothing says that one model is not served",
		async (_, reply) => {
			const engine = await opened();
			play([() => parts(["code", "A"])], body => (body.model === "code-model" ? reply : { text: HIGH }));
			await turn(engine);
			expect(asked("A")).toEqual(["code-model"]);
			expect(activity(engine).map(line)).toEqual(["code start code-model", "code failed code-model"]);
		},
		120_000,
	);

	test("a worker that already worked is not started over: what it did is not done twice", async () => {
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.txt"), "The notes.\n");
		const engine = await h.open(layout, {
			models: MODELS.map(id => modelSpec(h.recorder, { id })),
			model: "lead-model",
			agents: AGENTS,
			worker_activity: true,
		});
		play([() => parts(["code", "A"])], body =>
			body.messages.some(m => m.role === "tool") ? NOT_SERVED : call("read", { path: "notes.txt" }),
		);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "code-model"]);
		expect(engine.framesOf("retry")).toEqual([]);
	}, 120_000);
});

const OVERLOADED = error(529, "overloaded_error");
const waited = (reply: ScriptedReply & { status: number }, seconds: number): ScriptedReply => ({
	...reply,
	headers: { "retry-after": String(seconds) },
});
/** The core relay's answer to a worker's request: its own status and code, and the gateway's beside them. */
const relayed = (status: number, code: string, gateway?: { status: number; code?: string }): ScriptedReply & { status: number } => ({
	status,
	body: JSON.stringify({ error: { code, message: "the request failed", ...(gateway && { gateway }) } }),
});
const RELAYED_NOT_SERVED = relayed(502, "model_unavailable", { status: 404, code: "model_not_found" });
/** Replies to each request of the part in turn; the last reply answers every later request. */
const inTurn = (model: string, replies: ScriptedReply[]) => {
	let n = 0;
	return (body: ChatBody): ScriptedReply =>
		body.model === model ? replies[Math.min(n++, replies.length - 1)]! : { text: HIGH };
};

describe("a failed first request is sorted into one kind, and each kind has one action", () => {
	test("two overloads then an answer stay on the kind's model: a try again is no move", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], inTurn("code-model", [OVERLOADED, OVERLOADED, { text: HIGH }]));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "code-model", "code-model"]);
		expect(activity(engine).map(line)).toEqual(["code start code-model", "code end code-model"]);
		expect(lastResult()).toContain("12 passed");
	}, 120_000);

	test("three overloads move the part to the fallback once", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], inTurn("code-model", [OVERLOADED]));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "code-model", "code-model", "spare-model"]);
		expect(activity(engine).map(line)).toEqual([
			"code start code-model",
			"retry code-model -> spare-model unavailable",
			"code end spare-model",
		]);
		expect(new Set(activity(engine).map(f => f.id)).size).toBe(1);
	}, 120_000);

	test("a fallback that keeps failing ends the part: four requests, one move, never a third model", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], () => OVERLOADED);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "code-model", "code-model", "spare-model"]);
		expect(engine.framesOf("retry")).toHaveLength(1);
		expect(activity(engine).map(line).at(-1)).toBe("code failed spare-model");
	}, 120_000);

	test.each([
		["a server error", error(500, "server_error")],
		["an overload", error(503, "server_error")],
		["a limit that names its wait", waited(error(429, "rate_limit_exceeded"), 1)],
	] satisfies [string, ScriptedReply][])("%s is tried again on the same model", async (_, reply) => {
		const engine = await opened();
		play([() => parts(["research", "B"])], inTurn("research-model", [reply, { text: HIGH }]));
		await turn(engine);
		expect(asked("B")).toEqual(["research-model", "research-model"]);
		expect(engine.framesOf("retry")).toEqual([]);
	}, 120_000);

	test("a wait over a minute is not waited out: the part moves to the fallback at once", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], inTurn("code-model", [waited(OVERLOADED, 120)]));
		const started = Date.now();
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "spare-model"]);
		expect(Date.now() - started).toBeLessThan(60_000);
	}, 120_000);

	test.each([
		["a quota", waited(error(429, "account_limit"), 1)],
		["a refused sign-in", error(401, "invalid_api_key")],
		["a sign-in the relay refused", error(502, "model_authentication")],
		["a refusal of the content", error(400, "content_filter", "content_filter: the request was blocked")],
		["a malformed request", error(400, "invalid_request")],
	] satisfies [string, ScriptedReply][])("%s reaches no other model and is not tried again", async (_, reply) => {
		const engine = await opened();
		play([() => parts(["code", "A"])], body => (body.model === "code-model" ? reply : { text: HIGH }));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model"]);
		expect(activity(engine).map(line)).toEqual(["code start code-model", "code failed code-model"]);
	}, 120_000);

	test("a stream cut after its first token is not sent again or to another model", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], body => (body.model === "code-model" ? { cut: true } : { text: HIGH }));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model"]);
		expect(engine.framesOf("retry")).toEqual([]);
	}, 120_000);

	test("a tool call that completed is not run twice: an overload after it ends the part", async () => {
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.txt"), "The notes.\n");
		const engine = await h.open(layout, {
			models: MODELS.map(id => modelSpec(h.recorder, { id })),
			model: "lead-model",
			agents: AGENTS,
			worker_activity: true,
		});
		play([() => parts(["code", "A"])], body =>
			body.messages.some(m => m.role === "tool") ? OVERLOADED : call("read", { path: "notes.txt" }),
		);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "code-model"]);
		expect(engine.framesOf("retry")).toEqual([]);
	}, 120_000);

	test("a stop during the wait sends no further request", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], body => {
			if (body.model !== "code-model") return { text: HIGH };
			setTimeout(() => engine.send({ type: "stop" }), 500);
			return waited(OVERLOADED, 30);
		});
		engine.send(say("check the build"));
		const { settled } = await engine.driveTurn();
		expect(settled.outcome).toBe("stopped");
		expect(asked("A")).toEqual(["code-model"]);
		expect(engine.framesOf("retry")).toEqual([]);
	}, 120_000);

	test("a part given again on the lead's model is tried again there and has no fallback", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"]), body => again([runs(body)[0]!, "Show the test run."])], body =>
			body.model === "lead-model" ? OVERLOADED : { text: LOW },
		);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "lead-model", "lead-model", "lead-model"]);
		expect(engine.framesOf("retry").map(line)).toEqual(["retry code-model -> lead-model low_confidence"]);
	}, 120_000);
});

describe("through the core's relay, the gateway's own answer says whether a model is served", () => {
	test.each([
		["a model not served moves to the fallback at once", "code", RELAYED_NOT_SERVED, ["code-model", "spare-model"]],
		["a model not served with no fallback is asked once", "research", RELAYED_NOT_SERVED, ["research-model"]],
		[
			"another 404 of the gateway is tried again as before",
			"code",
			relayed(502, "model_unavailable", { status: 404 }),
			["code-model", "code-model", "code-model", "spare-model"],
		],
		[
			"an overload is tried again as before",
			"research",
			relayed(502, "model_unavailable", { status: 529 }),
			["research-model", "research-model", "research-model"],
		],
	] satisfies [string, string, ScriptedReply, string[]][])("%s", async (_, agent, reply, models) => {
		const engine = await opened();
		const own = `${agent}-model`;
		play([() => parts([agent, "A"])], body => (body.model === own ? reply : { text: HIGH }));
		await turn(engine);
		expect(asked("A")).toEqual(models);
		const moved = models.at(-1) === "spare-model";
		expect(engine.framesOf("retry").map(f => [f.from, f.to])).toEqual(moved ? [[own, "spare-model"]] : []);
	}, 120_000);
});

describe("each attempt's usage frame says what its response named and how it failed", () => {
	const attempts = (engine: EngineProcess) =>
		engine
			.framesOf("usage")
			.filter(f => f.subagent === true)
			.map(f => ({ model: f.model, named: f.response_model, failure: f.failure, status: f.status, failed: f.failed }));

	const overload = relayed(502, "model_unavailable", { status: 529 });

	test("two overloads then an answer naming another id: one frame each, the answer's named model as it named it", async () => {
		const engine = await opened();
		play(
			[() => parts(["code", "A"])],
			inTurn("code-model", [overload, overload, { text: HIGH, named: "code-model-2026-12" }]),
		);
		await turn(engine);
		const overloaded = { model: "code-model", named: undefined, failure: "transient", status: 529, failed: true };
		expect(attempts(engine)).toEqual([
			overloaded,
			overloaded,
			{ model: "code-model", named: "code-model-2026-12", failure: undefined, status: undefined, failed: false },
		]);
	}, 120_000);

	test("an answer that names no model leaves the frame without one: the asked model is not put in its place", async () => {
		const engine = await opened();
		play([() => parts(["research", "B"])], () => ({ text: HIGH }));
		await turn(engine);
		expect(attempts(engine)).toEqual([
			{ model: "research-model", named: undefined, failure: undefined, status: undefined, failed: false },
		]);
	}, 120_000);

	test("a name that is no model id is left out, and the rest of the frame stays", async () => {
		const engine = await opened();
		play([() => parts(["research", "B"])], () => ({ text: HIGH, named: "Some Model (free)" }));
		await turn(engine);
		expect(attempts(engine)).toEqual([
			{ model: "research-model", named: undefined, failure: undefined, status: undefined, failed: false },
		]);
	}, 120_000);

	test.each([
		["a model the gateway does not serve", RELAYED_NOT_SERVED, "not_served", 404],
		["another 404", relayed(502, "model_unavailable", { status: 404 }), "unknown", 404],
		["a spent account", relayed(429, "model_limit", { status: 429, code: "account_limit" }), "quota", 429],
		["a limit that names no wait", relayed(429, "model_limit", { status: 429 }), "unknown", 429],
		["a limit that names its wait", waited(relayed(429, "model_limit", { status: 429 }), 1), "transient", 429],
		["a refused sign-in", relayed(502, "model_authentication", { status: 401 }), "sign_in", 401],
		["a sign-in refused as a limit", relayed(502, "model_authentication", { status: 429 }), "sign_in", 429],
		["blocked content", relayed(400, "model_refused", { status: 400, code: "content_filter" }), "refusal", 400],
		["a malformed request", relayed(422, "model_refused", { status: 422 }), "malformed", 422],
		["a request too long", relayed(413, "model_refused", { status: 413 }), "too_long", 413],
		["a gateway the relay could not reach", relayed(502, "model_unavailable"), "transient", undefined],
		["a limit of the relay itself", relayed(429, "too_many_requests"), "unknown", undefined],
	] satisfies [string, ScriptedReply, string, number | undefined][])("%s", async (_, reply, kind, status) => {
		const engine = await opened();
		play([() => parts(["research", "B"])], body => (body.model === "research-model" ? reply : { text: HIGH }));
		await turn(engine);
		expect(attempts(engine)[0]).toEqual({ model: "research-model", named: undefined, failure: kind, status, failed: true });
	}, 120_000);

	test("a stream cut after its first token is one failed frame, with no status, and nothing is sent again", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"])], body => (body.model === "code-model" ? { cut: true } : { text: HIGH }));
		await turn(engine);
		const frames = attempts(engine);
		expect(frames).toHaveLength(1);
		expect(frames[0]).toMatchObject({ model: "code-model", failed: true, status: undefined });
	}, 120_000);
});

describe("a part is given again once, on the session's own model", () => {
	const better = (body: ChatBody): ScriptedReply => ({ text: body.model === "code-model" ? LOW : HIGH });

	test("a result of low confidence given again runs on the lead's model with the first result and what was wrong", async () => {
		const engine = await opened();
		play([() => parts(["code", "A"]), body => again([runs(body)[0]!, "The proof names no test run."])], better);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "lead-model"]);
		const second = of("A")[1]!;
		expect(systemText(second)).toContain("You do code work.");
		for (const given of ["Look A.", "confidence: low, no test was run", "The proof names no test run."])
			expect(assignment(second)).toContain(given);
		expect(activity(engine).map(line)).toEqual([
			"code start code-model",
			"code end code-model",
			"retry code-model -> lead-model low_confidence",
			"code start lead-model",
			"code end lead-model",
		]);
		const ids = activity(engine).map(f => f.id);
		expect(ids[1]).toBe(ids[0]);
		expect(new Set(ids.slice(2)).size).toBe(1);
		expect(ids[2]).not.toBe(ids[0]);
		expect(lastResult()).toContain("12 passed");
	}, 120_000);

	test("a retry with steps gives the worker the original task, first result and all reasons together", async () => {
		const engine = await opened();
		const steps = ["The proof names no test run.", "The build status is missing."];
		play(
			[
				() => parts(["code", "A"]),
				body =>
					call("task", {
						context: "Check the build.",
						tasks: [{ again: runs(body)[0]!, steps, solutionSpace: "one look" }],
					}),
			],
			better,
		);
		await turn(engine);
		const requests = workerBodies();
		expect(requests.map(body => body.model)).toEqual(["code-model", "lead-model"]);
		const retry = assignment(requests[1]!);
		for (const given of ["Look A.", LOW, ...steps]) expect(retry).toContain(given);
	}, 120_000);

	test("a result that failed the lead's check is given again as a failed check", async () => {
		const engine = await opened();
		play(
			[() => parts(["research", "B"]), body => again([runs(body)[0]!, "The second source does not say that."])],
			() => ({ text: HIGH }),
		);
		await turn(engine);
		expect(asked("B")).toEqual(["research-model", "lead-model"]);
		expect(engine.framesOf("retry").map(line)).toEqual(["retry research-model -> lead-model check_failed"]);
	}, 120_000);

	test.each([
		["by the id of the first run", 0],
		["by the id of the second run", 1],
	] satisfies [string, number][])(
		"a third run of the part, asked %s, does not run: the lead is told to report both results",
		async (_, which) => {
			const engine = await opened();
			play(
				[
					() => parts(["code", "A"]),
					body => again([runs(body)[0]!, "The proof names no test run."]),
					body => again([runs(body)[which]!, "Try once more."]),
				],
				() => ({ text: LOW }),
			);
			await turn(engine);
			expect(asked("A")).toEqual(["code-model", "lead-model"]);
			expect(workerBodies()).toHaveLength(2);
			expect(lastResult()).toContain("already given again once");
			expect(lastResult().split("confidence: low, no test was run").length - 1).toBe(2);
			expect(engine.framesOf("retry")).toHaveLength(1);
		},
		120_000,
	);

	test("two items that give the same part again in one call run it once", async () => {
		const engine = await opened();
		play(
			[
				() => parts(["code", "A"]),
				body => again([runs(body)[0]!, "No test run."], [runs(body)[0]!, "No test run."]),
			],
			better,
		);
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "lead-model"]);
		expect(toolTexts(h.recorder.chatBodies.filter(isLead).at(-1)!).join("\n")).toMatch(
			/being given again by another item|already given again once/,
		);
	}, 120_000);

	test("two parts of one kind are two parts: giving one again leaves the other its own one time", async () => {
		const engine = await opened();
		play(
			[
				() => parts(["code", "A"], ["code", "B"]),
				body => again([runs(body)[0]!, "No test run."]),
				body => again([runs(body)[1]!, "No test run."]),
			],
			better,
		);
		await turn(engine);
		expect([...asked("A"), ...asked("B")].sort()).toEqual(["code-model", "code-model", "lead-model", "lead-model"]);
		expect(engine.framesOf("retry")).toHaveLength(2);
	}, 120_000);

	test("two parts of one kind and one name, given in two calls, are two parts", async () => {
		const engine = await opened();
		play(
			[
				() => parts(["code", "A"]),
				() => parts(["code", "A"]),
				body => again([runs(body)[0]!, "No test run."]),
				body => again([runs(body)[1]!, "No test run."]),
			],
			better,
		);
		await turn(engine);
		const lead = h.recorder.chatBodies.filter(isLead).at(-1)!;
		expect(new Set(runs(lead)).size).toBe(4);
		expect(asked("A")).toEqual(["code-model", "code-model", "lead-model", "lead-model"]);
		expect(engine.framesOf("retry")).toHaveLength(2);
	}, 120_000);

	test("an id that names no run of the session does not run", async () => {
		const engine = await opened();
		play([() => again(["no-such-run", "Do it better."])], () => ({ text: HIGH }));
		await turn(engine);
		expect(workerBodies()).toHaveLength(0);
		expect(lastResult()).toContain("names no run of this session");
	}, 120_000);

	test.each([
		[
			"declined",
			error(400, "content_filter", "content_filter: the request was blocked"),
			"is not given to another model",
		],
		["stopped by a limit", error(429, "rate_limit_exceeded"), "waiting on that limit"],
		["denied access", error(403, "model_not_found"), "names no run of this session"],
	] satisfies [string, ScriptedReply, string][])(
		"a part the worker's model %s is not given again: no other model is asked",
		async (_, reply, told) => {
			const engine = await opened();
			play([() => parts(["code", "A"]), body => again([runs(body)[0]!, "Do it anyway."])], body =>
				body.model === "code-model" ? reply : { text: HIGH },
			);
			await turn(engine);
			expect(workerBodies().map(b => b.model)).toEqual(["code-model"]);
			expect(lastResult()).toContain(told);
			expect(engine.framesOf("retry")).toEqual([]);
		},
		120_000,
	);
});

describe("what the core did not ask for is not sent", () => {
	test("a core that does not read the frames of parts gets none, and its parts still move", async () => {
		const engine = await opened({ worker_activity: undefined });
		play([() => parts(["code", "A"])], body => (body.model === "code-model" ? NOT_SERVED : { text: HIGH }));
		await turn(engine);
		expect(asked("A")).toEqual(["code-model", "spare-model"]);
		expect(activity(engine)).toEqual([]);
	}, 120_000);

	test("a core that reads them gets them for a session with no agent of its own", async () => {
		const engine = await h.open(await makeLayout(), { worker_activity: true });
		play([() => parts(["task", "A"])], () => ({ text: HIGH }));
		await turn(engine);
		expect(activity(engine).map(line)).toEqual(["task start recorded-model", "task end recorded-model"]);
	}, 120_000);

	test("`task` takes `again` only in a session that gives parts", async () => {
		const taskTool = (b: ChatBody) => JSON.stringify(b.tools!.find(t => t.function.name === "task"));
		const plain = await h.open(await makeLayout());
		play([], () => ({ text: HIGH }));
		await turn(plain);
		expect(taskTool(h.recorder.chatBodies[0]!)).not.toContain('"again"');
		h.recorder.reset();
		const giving = await opened();
		play([], () => ({ text: HIGH }));
		await turn(giving);
		expect(taskTool(h.recorder.chatBodies[0]!)).toContain('"again"');
	}, 120_000);
});

describe("the routes of `open`", () => {
	const open = (agents: unknown[], extra: Record<string, unknown> = {}) =>
		JSON.stringify({
			type: "open",
			version: 1,
			system_prompt: "",
			tools: [],
			model: "lead-model",
			effort: "none",
			session: "conversation-1",
			mcp_servers: [],
			result_max: 32_000,
			models: MODELS.map(id => ({
				id,
				api: "openai-completions",
				base_url: "http://127.0.0.1:1/v1",
				context_window: 32_000,
				max_output: 4096,
				reasoning: false,
				images: false,
			})),
			subagents: { depth: 1, at_once: 4, answers: 30, turn_requests: 120 },
			agents,
			...extra,
		});

	test("a route is read with its model and its fallback, and an agent with none has none", () => {
		const parsed = parseCoreFrame(open(AGENTS));
		if (parsed.type !== "open") throw new Error("Expected an open frame");
		expect(parsed.agents).toEqual(AGENTS);
		expect(parsed.worker_activity).toBe(false);
		expect(parseCoreFrame(open([], { worker_activity: true }))).toMatchObject({ worker_activity: true });
	});

	test.each([
		["a model that is not in models", { model: "other-model" }, '"other-model" is not in "models"'],
		[
			"a fallback that is not in models",
			{ model: "code-model", fallback: "other-model" },
			'"other-model" is not in "models"',
		],
		[
			"a fallback that is its own model",
			{ model: "code-model", fallback: "code-model" },
			'"fallback" is its own "model"',
		],
		["no model", { fallback: "spare-model" }, '"model" must be a string'],
		["a route that is no object", "code-model", '"route" must be an object'],
	] satisfies [string, unknown, string][])("%s is refused", (_, route, problem) => {
		expect(() => parseCoreFrame(open([{ ...worker("code"), route }]))).toThrow(problem);
	});
});
