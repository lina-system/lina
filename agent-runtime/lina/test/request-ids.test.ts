/** Each HTTP request of a worker session is one `usage` frame under the id it was sent with (docs/core/engine.md). */
import { describe, expect, test } from "bun:test";
import { type EngineProcess, makeLayout, modelSpec, say, useHarness } from "./engine-process";
import type { ScriptedReply } from "./recorder";

const h = useHarness();
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
/** The relay's answer to a request whose effort the gateway refused, which the engine sends again with another one. */
const EFFORT_REFUSED: ScriptedReply = {
	status: 400,
	body: JSON.stringify({
		error: {
			code: "model_refused",
			message: "Unsupported value: reasoning_effort 'high' is not supported. Supported values are: 'low' and 'medium'.",
			gateway: { status: 400 },
		},
	}),
};
const EMPTY: ScriptedReply = { text: "", usage: { prompt_tokens: 9, completion_tokens: 0, total_tokens: 9 } };

async function turn(replies: ScriptedReply[], open: Record<string, unknown>): Promise<EngineProcess> {
	const engine = await h.open(await makeLayout(), {
		models: [modelSpec(h.recorder, { reasoning: true })],
		effort: "high",
		...open,
	});
	h.recorder.script(...replies);
	engine.send(say("check the build"));
	await engine.driveTurn();
	return engine;
}
const sent = () => h.recorder.requests.filter(r => r.url.endsWith("/chat/completions")).map(r => r.id);

describe("a session opened with request_ids", () => {
	test("a request refused for its effort and the one sent in its place are two frames under two ids", async () => {
		const engine = await turn([EFFORT_REFUSED, { text: "Done." }], { request_ids: true });
		const frames = engine.framesOf("usage");
		expect(sent()).toHaveLength(2);
		for (const id of sent()) expect(id).toMatch(UUID);
		expect(new Set(sent()).size).toBe(2);
		expect(frames.map(f => f.request)).toEqual(sent());
		expect(frames.map(f => [f.failed, f.failure, f.status])).toEqual([
			[true, "malformed", 400],
			[false, undefined, undefined],
		]);
		expect(frames.map(f => [f.measured, f.prompt_tokens])).toEqual([
			[false, undefined],
			[true, 11],
		]);
		expect(frames[1]!.started_at as number).toBeGreaterThanOrEqual(
			(frames[0]!.started_at as number) + (frames[0]!.duration_ms as number),
		);
	}, 60_000);

	test("an empty answer the engine asks again is a frame of its own with its own tokens", async () => {
		const engine = await turn([EMPTY, { text: "Done." }], { request_ids: true });
		const frames = engine.framesOf("usage");
		expect(sent()).toHaveLength(2);
		expect(frames.map(f => f.request)).toEqual(sent());
		expect(frames.map(f => [f.failed, f.prompt_tokens])).toEqual([
			[false, 9],
			[false, 11],
		]);
	}, 60_000);

	test("the relay is told who asked: the run itself or its subagent", async () => {
		const part = { agent: "task", name: "A", task: "Look A.", solutionSpace: "one look" };
		const asks: ScriptedReply = { toolCall: { name: "task", arguments: { context: "Check.", tasks: [part] } } };
		const engine = await turn([asks, { text: "Looked." }, { text: "Done." }], { request_ids: true });
		const by = h.recorder.requests.filter(r => r.url.endsWith("/chat/completions")).map(r => r.by);
		expect(by).toEqual(["run", "subagent", "run"]);
		expect(engine.framesOf("usage").map(f => f.subagent === true)).toEqual([false, true, false]);
		expect(engine.framesOf("usage").map(f => f.request)).toEqual(sent());
	}, 60_000);
});

test("a session opened without request_ids sends no id and reports a message once, as before", async () => {
	const engine = await turn([EFFORT_REFUSED, { text: "Done." }], {});
	expect(sent()).toEqual([undefined, undefined]);
	expect(engine.framesOf("usage").map(f => [f.request, f.failed])).toEqual([[undefined, false]]);
}, 60_000);
