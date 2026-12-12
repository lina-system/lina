/** The frames the core sends to end a turn for repeated calls: `hold`, the refusal, then `stop` (lina#259, docs/core/engine.md). */
import { describe, expect, test } from "bun:test";
import { call, type EngineProcess, makeLayout, say, useHarness } from "./engine-process";

const h = useHarness();
const refusal = (engine: EngineProcess, ask: { id: unknown }) => engine.send({ type: "verdict", id: ask.id, verdict: "block", reason: "This call did not run." });

async function askedForARead(): Promise<{ engine: EngineProcess; ask: { id: unknown } }> {
	const engine = await h.open(await makeLayout());
	h.recorder.script(call("read", { path: "notes.txt" }), { text: "Done." });
	engine.send(say("read the notes"));
	return { engine, ask: await engine.nextOfType("ask") };
}

describe("the end of a turn for repeated calls", () => {
	test("hold before the refusal keeps the engine from its next request, though the stop comes 500 ms later", async () => {
		const { engine, ask } = await askedForARead();
		engine.send({ type: "hold" });
		refusal(engine, ask);
		await engine.nextOfType("held");
		await Bun.sleep(500);
		engine.send({ type: "stop" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(h.recorder.chatBodies).toHaveLength(1);
	}, 90_000);

	test("without the hold, the refusal alone lets the engine ask the model again before the stop is read", async () => {
		const { engine, ask } = await askedForARead();
		refusal(engine, ask);
		await Bun.sleep(500);
		engine.send({ type: "stop" });
		expect(h.recorder.chatBodies).toHaveLength(2);
	}, 90_000);
});
