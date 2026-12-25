/** Concurrent startup initialization, cancellation, crash recovery, and broken-home checks for `agent.db`. */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { type EngineProcess, type Layout, makeLayout, openFrame, say, useHarness } from "./engine-process";

const h = useHarness();

const PRELOAD_SOURCE = `
import { Database } from "bun:sqlite";
import * as fs from "node:fs";

const readyPath = process.env.LINA_TEST_HOLD_DB_READY;
const releasePath = process.env.LINA_TEST_HOLD_DB_RELEASE;
const origRun = Database.prototype.run;
let held = false;

if (readyPath && releasePath) {
	Database.prototype.run = function (sql: string, ...args: unknown[]) {
		const result = origRun.apply(this, [sql, ...args] as Parameters<typeof origRun>);
		if (
			!held &&
			this.filename.endsWith("agent.db") &&
			typeof sql === "string" &&
			sql.includes("CREATE TABLE IF NOT EXISTS auth_schema_version")
		) {
			held = true;
			fs.writeFileSync(readyPath, "ready");
			const deadline = Date.now() + 30_000;
			while (!fs.existsSync(releasePath)) {
				if (Date.now() >= deadline) throw new Error("timed out waiting for release signal");
				Bun.sleepSync(25);
			}
		}
		return result;
	};
}
`;

async function writePreload(layout: Layout): Promise<string> {
	const preload = path.join(layout.tmp, "hold-agent-db.ts");
	await Bun.write(preload, PRELOAD_SOURCE);
	return preload;
}

async function waitForFile(filePath: string, owner?: EngineProcess, timeoutMs = 15_000): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	for (;;) {
		if (await Bun.file(filePath).exists()) return;
		if (owner) {
			const exited = await Promise.race([owner.exited, Bun.sleep(20).then(() => undefined)]);
			if (exited !== undefined) {
				throw new Error(`process exited (${exited}) before creating ${filePath}; seen=${JSON.stringify(owner.seen)}\nstderr=${owner.stderr}`);
			}
		} else {
			await Bun.sleep(20);
		}
		if (Date.now() >= deadline) throw new Error(`timed out waiting for ${filePath}`);
	}
}

async function waitForInitLock(engineHome: string, timeoutMs = 15_000): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	const lockPath = path.join(engineHome, "agent.db.init.lock");
	while (Date.now() < deadline) {
		if (await Bun.file(lockPath).exists()) return;
		await Bun.sleep(20);
	}
	throw new Error(`timed out waiting for ${lockPath}`);
}

describe("concurrent engine startup in a new home", () => {
	test("four sessions all open when creating agent.db takes more than 5 seconds", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "creator-ready");
		const release = path.join(layout.tmp, "creator-release");
		h.recorder.script(
			{ text: "one" },
			{ text: "two" },
			{ text: "three" },
			{ text: "four" },
		);

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "concurrent-1" }));
		creator.send(say("hello 1"));
		await waitForFile(ready, creator);

		const peers = await Promise.all(
			[2, 3, 4].map(async i => {
				const engine = await h.start(layout);
				engine.send(openFrame(h.recorder, { session: `concurrent-${i}` }));
				engine.send(say(`hello ${i}`));
				return engine;
			}),
		);

		// Keep the write lock held past the legacy ~4.7s busy-retry budget.
		await Bun.sleep(5_500);
		await Bun.write(release, "go");

		const settled = await Promise.all([creator, ...peers].map(engine => engine.untilSettled(30_000)));
		for (const frame of settled) expect(frame).toMatchObject({ type: "settled", outcome: "completed" });
		for (const engine of [creator, ...peers]) expect(engine.framesOf("error")).toEqual([]);
	}, 60_000);

	test("sessions stopped, closed on stdin, or terminated while waiting end at once", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "cancel-ready");
		const release = path.join(layout.tmp, "cancel-release");
		h.recorder.script({ text: "creator-ok" });

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "cancel-creator" }));
		creator.send(say("hold"));
		await waitForFile(ready, creator);
		await waitForInitLock(layout.engineHome);

		const stopped = await h.start(layout);
		const closed = await h.start(layout);
		const termed = await h.start(layout);
		stopped.send(openFrame(h.recorder, { session: "cancel-stop" }));
		stopped.send(say("wait"));
		closed.send(openFrame(h.recorder, { session: "cancel-eof" }));
		termed.send(openFrame(h.recorder, { session: "cancel-term" }));
		await Bun.sleep(250);

		const t0 = Date.now();
		stopped.send({ type: "stop" });
		closed.endInput();
		process.kill(termed.pid, "SIGTERM");

		const [stopFrame, stopExit, eofExit, termExit] = await Promise.all([
			stopped.untilSettled(2_000),
			stopped.exited,
			closed.exited,
			termed.exited,
		]);
		const elapsed = Date.now() - t0;
		expect(stopFrame).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(stopExit).toBe(0);
		expect(eofExit).toBe(0);
		expect(termExit).toBeDefined();
		expect(elapsed).toBeLessThan(1_500);

		await Bun.write(release, "go");
		expect(await creator.untilSettled(30_000)).toMatchObject({ type: "settled", outcome: "completed" });
	}, 60_000);

	test("SIGKILL of the creating session lets waiting sessions open cleanly", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "crash-ready");
		const release = path.join(layout.tmp, "crash-release");
		h.recorder.script({ text: "two" }, { text: "three" }, { text: "four" });

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "crash-1" }));
		creator.send(say("crash"));
		await waitForFile(ready, creator);

		const peers = await Promise.all(
			[2, 3, 4].map(async i => {
				const engine = await h.start(layout);
				engine.send(openFrame(h.recorder, { session: `crash-${i}` }));
				engine.send(say(`after crash ${i}`));
				return engine;
			}),
		);
		await Bun.sleep(250);

		process.kill(creator.pid, "SIGKILL");
		await creator.exited;

		const settled = await Promise.all(peers.map(engine => engine.untilSettled(30_000)));
		for (const frame of settled) expect(frame).toMatchObject({ type: "settled", outcome: "completed" });
		for (const engine of peers) expect(engine.framesOf("error")).toEqual([]);
	}, 60_000);

	test("a broken engine home fails promptly with an error naming agent.db", async () => {
		const layout = await makeLayout();
		await fs.mkdir(path.join(layout.engineHome, "agent.db"));
		const engine = await h.start(layout);
		const t0 = Date.now();
		engine.send(openFrame(h.recorder, { session: "broken-home" }));
		const error = await engine.nextOfType("error", 10_000);
		const elapsed = Date.now() - t0;
		expect(String(error.message)).toContain("agent.db");
		expect(elapsed).toBeLessThan(10_000);
		expect(await engine.exited).not.toBe(0);
	}, 30_000);

	test("four sessions open cleanly in a home that already has agent.db", async () => {
		const layout = await makeLayout();
		h.recorder.script({ text: "seed" }, { text: "one" }, { text: "two" }, { text: "three" }, { text: "four" });
		const seed = await h.open(layout, { session: "seed" });
		seed.send(say("seed"));
		expect(await seed.untilSettled(30_000)).toMatchObject({ type: "settled", outcome: "completed" });
		seed.endInput();
		await seed.exited;

		const engines = await Promise.all(
			[1, 2, 3, 4].map(async i => {
				const engine = await h.start(layout);
				engine.send(openFrame(h.recorder, { session: `warm-${i}` }));
				engine.send(say(`warm ${i}`));
				return engine;
			}),
		);
		const settled = await Promise.all(engines.map(engine => engine.untilSettled(30_000)));
		for (const frame of settled) expect(frame).toMatchObject({ type: "settled", outcome: "completed" });
		for (const engine of engines) expect(engine.framesOf("error")).toEqual([]);
	}, 60_000);
});
