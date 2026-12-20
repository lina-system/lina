/** Verifies that opening a session makes no outbound network requests or connections. */
import { describe, expect, test } from "bun:test";
import { makeLayout, say, useHarness } from "./engine-process";
import { SETTLE_MS } from "./recorder";

const h = useHarness();
const describeSeen = () => JSON.stringify({ requests: h.recorder.requests, connections: h.recorder.connections() }, null, 2);

describe("engine startup is silent", () => {
	test("lina: opening a session sends no request and opens no connection", async () => {
		const connectionsBefore = h.recorder.connections();
		const engine = await h.open(await makeLayout());
		try {
			expect((await engine.next()).type).toBe("rewrite");
			await Bun.sleep(SETTLE_MS);
		} finally {
			engine.endInput();
			await engine.exited;
		}
		expect(h.recorder.requests, describeSeen()).toEqual([]);
		expect(h.recorder.connections() - connectionsBefore, describeSeen()).toBe(0);
	}, 60_000);

	test("lina: the recorder does see the model call once say runs (the wiring is live)", async () => {
		const engine = await h.open(await makeLayout());
		try {
			await engine.nextOfType("rewrite");
			engine.send(say("ping"));
			expect((await engine.untilSettled()).outcome).toBe("completed");
		} finally {
			engine.endInput();
			await engine.exited;
		}
		expect(h.recorder.requests.length, describeSeen()).toBeGreaterThan(0);
		for (const req of h.recorder.requests) {
			expect(`${req.method} ${req.url}`, describeSeen()).toMatch(/^POST .*\/chat\/completions$/);
		}
	}, 90_000);
});
