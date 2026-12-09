/**
 * LINA's engine sends nothing to the outside until a model call. Every outbound address (proxy
 * variables, provider base URL variables, the gateway provider) points at a local recorder; a headless
 * engine that opens a session must leave the recorder with no request and no connection.
 *
 * The wait before asserting is 10 s. The startup work these tests guard against (catalogue fetch,
 * provider list reads, connection prewarm, marketplace and update checks) is scheduled within the first
 * second or two of a session; 10 s is several times that on a loaded CI host and still short.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { EngineProcess, makeLayout, openFrame } from "./engine-process";
import { type Recorder, SETTLE_MS, startRecorder } from "./recorder";

let recorder: Recorder;

beforeAll(async () => {
	recorder = await startRecorder();
});

afterAll(async () => {
	await recorder.close();
});

function describeSeen(): string {
	return JSON.stringify({ requests: recorder.requests, connections: recorder.connections() }, null, 2);
}

describe("engine startup is silent", () => {
	test("lina: opening a session sends no request and opens no connection", async () => {
		const layout = await makeLayout();
		recorder.reset();
		const connectionsBefore = recorder.connections();
		const engine = new EngineProcess(layout, recorder);
		try {
			const hello = await engine.next();
			expect(hello.type).toBe("hello");
			engine.send(openFrame(recorder));
			const rewrite = await engine.next();
			expect(rewrite.type).toBe("rewrite");
			await Bun.sleep(SETTLE_MS);
		} finally {
			engine.endInput();
			await engine.exited;
		}
		expect(recorder.requests, describeSeen()).toEqual([]);
		expect(recorder.connections() - connectionsBefore, describeSeen()).toBe(0);
	}, 60_000);

	test("lina: the recorder does see the model call once say runs (the wiring is live)", async () => {
		const layout = await makeLayout();
		recorder.reset();
		const engine = new EngineProcess(layout, recorder);
		try {
			await engine.nextOfType("hello");
			engine.send(openFrame(recorder));
			await engine.nextOfType("rewrite");
			engine.send({ type: "say", text: "ping", when: "now" });
			const settled = await engine.untilSettled();
			expect(settled.outcome).toBe("completed");
		} finally {
			engine.endInput();
			await engine.exited;
		}
		expect(recorder.requests.length, describeSeen()).toBeGreaterThan(0);
		for (const request of recorder.requests) {
			expect(`${request.method} ${request.url}`, describeSeen()).toMatch(/^POST .*\/chat\/completions$/);
		}
	}, 90_000);
});
