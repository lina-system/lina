import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { EngineProcess, makeLayout, openFrame, type Layout } from "./engine-process";
import { startRecorder, type Recorder } from "./recorder";

const CANARY = "CANARY-245-USER-TEXT";

let recorder: Recorder;
const started: EngineProcess[] = [];

beforeAll(async () => {
	recorder = await startRecorder();
});

afterAll(async () => {
	await recorder.close();
});

afterEach(() => {
	for (const engine of started.splice(0)) engine.kill();
	recorder.reset();
});

async function filesUnder(root: string, dir: string, skipTopLevel: readonly string[] = []): Promise<string[]> {
	let entries;
	try {
		entries = await fs.readdir(dir, { recursive: true, withFileTypes: true });
	} catch (error) {
		if (isMissing(error)) return [];
		throw error;
	}
	return entries
		.filter(entry => entry.isFile())
		.map(entry => path.relative(root, path.join(entry.parentPath, entry.name)))
		.filter(relative => !skipTopLevel.includes(relative.split(path.sep)[0] ?? ""))
		.sort();
}

describe("a gateway 400 under the lina entry", () => {
	test("writes the rejected request under the engine home and nowhere else", async () => {
		const layout = await makeLayout();
		// The harness points TMPDIR, and bun's cache, at layout.tmp. That folder is not the user home.
		const scratch = [path.basename(layout.engineHome), path.basename(layout.tmp)];
		const outsideBefore = await filesUnder(layout.root, layout.root, scratch);
		const engine = await start(layout);
		recorder.script({
			status: 400,
			body: JSON.stringify({ error: { message: "bad request", type: "invalid_request_error" } }),
		});
		engine.send(openFrame(recorder));
		engine.send({ type: "say", text: CANARY, when: "now" });
		const settled = await engine.untilSettled();
		expect(settled.outcome).toBe("failed");

		const outsideAfter = await filesUnder(layout.root, layout.root, scratch);
		expect(outsideAfter).toEqual(outsideBefore);

		const kept = await filesUnder(layout.engineHome, layout.engineHome);
		const dumps = kept.filter(relative => relative.includes(`${path.sep}http-400-requests${path.sep}`));
		expect(dumps.length).toBeGreaterThan(0);
		const bodies = await Promise.all(dumps.map(relative => fs.readFile(path.join(layout.engineHome, relative), "utf8")));
		expect(bodies.some(body => body.includes(CANARY))).toBe(true);
	}, 90_000);
});

function isMissing(error: unknown): boolean {
	return typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT";
}

async function start(layout: Layout): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder);
	started.push(engine);
	expect(await engine.next()).toEqual({ type: "hello", version: 1 });
	return engine;
}
