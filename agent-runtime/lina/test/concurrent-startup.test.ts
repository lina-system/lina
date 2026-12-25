/** Concurrent startup initialization, cancellation, crash recovery, and broken-home checks for `agent.db`. */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { stopStartupQueue } from "../entry";
import {
	answerOf,
	call,
	type EngineProcess,
	HOST_SEARCH,
	type Layout,
	makeLayout,
	openFrame,
	say,
	toolResult,
	useHarness,
	userTexts,
} from "./engine-process";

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

async function writeHandleSpyPreload(layout: Layout): Promise<string> {
	const hostPath = path.resolve(import.meta.dir, "../host.ts");
	const preload = path.join(layout.tmp, "spy-engine-handle.ts");
	const source = `
import * as fs from "node:fs";
import { Engine } from ${JSON.stringify(hostPath)};

const logPath = process.env.LINA_TEST_HANDLED_LOG;
const origHandle = Engine.prototype.handle;
Engine.prototype.handle = function (frame: { type: string; id?: string; text?: string }) {
	if (logPath) {
		const entry: Record<string, string> = { type: frame.type };
		if (frame.id !== undefined) entry.id = frame.id;
		if (frame.text !== undefined) entry.text = frame.text;
		fs.appendFileSync(logPath, JSON.stringify(entry) + "\\n");
	}
	return origHandle.call(this, frame);
};
`;
	await Bun.write(preload, source);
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

	test("sessions ended by EOF, EOF after stop, malformed frame, or SIGTERM while waiting end at once", async () => {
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

		const closed = await h.start(layout);
		const stoppedThenClosed = await h.start(layout);
		const termed = await h.start(layout);
		const malformed = await h.start(layout);
		closed.send(openFrame(h.recorder, { session: "cancel-eof" }));
		stoppedThenClosed.send(openFrame(h.recorder, { session: "cancel-stop-eof" }));
		stoppedThenClosed.send(say("drop"));
		termed.send(openFrame(h.recorder, { session: "cancel-term" }));
		malformed.send(openFrame(h.recorder, { session: "cancel-malformed" }));
		await Bun.sleep(250);

		const t0 = Date.now();
		closed.endInput();
		stoppedThenClosed.send({ type: "stop" });
		process.kill(termed.pid, "SIGTERM");
		malformed.send({ type: "line", line: "late" });

		const stopFrame = await stoppedThenClosed.untilSettled(2_000);
		stoppedThenClosed.endInput();

		const [eofExit, stopEofExit, termExit, malformedError, malformedExit] = await Promise.all([
			closed.exited,
			stoppedThenClosed.exited,
			termed.exited,
			malformed.nextOfType("error", 2_000),
			malformed.exited,
		]);
		const elapsed = Date.now() - t0;
		expect(stopFrame).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(eofExit).toBe(0);
		expect(stopEofExit).toBe(0);
		expect(termExit).toBeDefined();
		expect(malformedError).toMatchObject({ type: "error", name: "malformed" });
		expect(malformedExit).not.toBe(0);
		expect(elapsed).toBeLessThan(1_500);

		await Bun.write(release, "go");
		expect(await creator.untilSettled(30_000)).toMatchObject({ type: "settled", outcome: "completed" });
	}, 60_000);

	test("stop during startup settles prior says at once and keeps the session open for later says", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "resume-ready");
		const release = path.join(layout.tmp, "resume-release");
		h.recorder.script(
			{ text: "reply-1" },
			{ text: "reply-2" },
			{ text: "reply-3" },
			{ text: "reply-4" },
		);

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "resume-creator" }));
		creator.send(say("hold"));
		await waitForFile(ready, creator);
		await waitForInitLock(layout.engineHome);

		const resumed = await h.start(layout);
		const multi = await h.start(layout);
		const idleStop = await h.start(layout);
		resumed.send(openFrame(h.recorder, { session: "resume-one-stop-two" }));
		multi.send(openFrame(h.recorder, { session: "resume-multi" }));
		idleStop.send(openFrame(h.recorder, { session: "resume-idle-stop" }));
		await Bun.sleep(250);

		resumed.send(say("one"));
		resumed.send({ type: "stop" });
		resumed.send(say("two"));

		multi.send(say("drop-a"));
		multi.send(say("drop-b"));
		multi.send({ type: "stop" });
		multi.send({ type: "stop" });
		multi.send(say("drop-c"));
		multi.send({ type: "stop" });
		multi.send(say("final-after-stops"));

		idleStop.send({ type: "stop" });
		idleStop.send(say("after-idle-stop"));

		// Prior says settle stopped immediately while agent.db is still held.
		expect(await resumed.untilSettled(2_000)).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(await multi.untilSettled(2_000)).toEqual({ type: "settled", says: 2, outcome: "stopped" });
		expect(await multi.untilSettled(2_000)).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		await Bun.sleep(150);
		expect(resumed.framesOf("settled")).toEqual([{ type: "settled", says: 1, outcome: "stopped" }]);
		expect(multi.framesOf("settled")).toEqual([
			{ type: "settled", says: 2, outcome: "stopped" },
			{ type: "settled", says: 1, outcome: "stopped" },
		]);
		expect(idleStop.framesOf("settled")).toEqual([]);

		// Release agent.db; every session finishes starting on the same process and answers its queued say.
		await Bun.write(release, "go");

		const [creatorSettled, resumedSettled, multiSettled, idleSettled] = await Promise.all([
			creator.untilSettled(30_000),
			resumed.untilSettled(30_000),
			multi.untilSettled(30_000),
			idleStop.untilSettled(30_000),
		]);
		expect(creatorSettled).toMatchObject({ type: "settled", outcome: "completed" });
		expect(resumedSettled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(multiSettled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(idleSettled).toEqual({ type: "settled", says: 1, outcome: "completed" });

		for (const engine of [creator, resumed, multi, idleStop]) expect(engine.framesOf("error")).toEqual([]);
		expect(resumed.framesOf("settled")).toHaveLength(2);
		expect(multi.framesOf("settled")).toHaveLength(3);
		expect(idleStop.framesOf("settled")).toHaveLength(1);
		expect(answerOf(resumed.seen).length).toBeGreaterThan(0);
		expect(answerOf(multi.seen).length).toBeGreaterThan(0);
		expect(answerOf(idleStop.seen).length).toBeGreaterThan(0);

		const sent = userTexts(h.recorder.chatBodies);
		expect(sent).toContain("two");
		expect(sent).toContain("final-after-stops");
		expect(sent).toContain("after-idle-stop");
		for (const dropped of ["one", "drop-a", "drop-b", "drop-c"]) {
			expect(sent).not.toContain(dropped);
		}
	}, 60_000);

	test("stop during startup drops and counts a queued note and runs a note queued after it", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "note-ready");
		const release = path.join(layout.tmp, "note-release");
		h.recorder.script({ text: "creator-reply" }, { text: "note-reply" });

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "note-creator" }));
		creator.send(say("hold"));
		await waitForFile(ready, creator);
		await waitForInitLock(layout.engineHome);

		const noteOnly = await h.start(layout);
		noteOnly.send(openFrame(h.recorder, { session: "resume-note", worker_activity: true }));

		const droppedNoteId = crypto.randomUUID();
		const keptNoteId = crypto.randomUUID();
		noteOnly.send({ type: "note", note_id: droppedNoteId, text: "dropped note before stop" });
		noteOnly.send({ type: "stop" });
		noteOnly.send({ type: "note", note_id: keptNoteId, text: "kept note after stop" });

		expect(await noteOnly.untilSettled(2_000)).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(noteOnly.framesOf("noted")).toEqual([]);

		await Bun.write(release, "go");

		const noted = await noteOnly.nextOfType("noted", 30_000);
		const [creatorSettled, noteSettled] = await Promise.all([
			creator.untilSettled(30_000),
			noteOnly.untilSettled(30_000),
		]);
		expect(creatorSettled).toMatchObject({ type: "settled", outcome: "completed" });
		expect(noted).toEqual({ type: "noted", note_id: keptNoteId, outcome: "queued" });
		expect(noteSettled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(noteOnly.framesOf("noted")).toEqual([{ type: "noted", note_id: keptNoteId, outcome: "queued" }]);
		expect(noteOnly.framesOf("error")).toEqual([]);

		const sent = userTexts(h.recorder.chatBodies);
		expect(sent.some(t => t.includes("kept note after stop"))).toBe(true);
		expect(sent.some(t => t.includes("dropped note before stop"))).toBe(false);
	}, 60_000);

	test("stop during startup prevents pre-stop background_result and hold frames from affecting later turns", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const ready = path.join(layout.tmp, "mixed-ready");
		const release = path.join(layout.tmp, "mixed-release");
		h.recorder.script(call("search", { query: "status" }), { text: "mixed-ok" });

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "mixed-creator" }));
		await waitForFile(ready, creator);
		await waitForInitLock(layout.engineHome);

		const mixed = await h.start(layout);
		mixed.send(
			openFrame(h.recorder, {
				session: "resume-mixed",
				worker_activity: true,
				async_jobs: true,
				tools: [HOST_SEARCH],
			}),
		);

		const now = Date.now();
		const droppedNoteId = crypto.randomUUID();
		const droppedJobId = "44444444-4444-4444-8444-444444444444";
		const keptJobId = "55555555-5555-4555-8555-555555555555";
		mixed.send(say("dropped say before stop"));
		mixed.send({ type: "note", note_id: droppedNoteId, text: "dropped mixed note" });
		mixed.send({
			type: "background_result",
			items: [
				{
					id: droppedJobId,
					label: "Dropped job",
					status: "completed",
					text: "dropped background finding",
					observed_at: now - 10,
					queued_at: now,
				},
			],
		});
		mixed.send({ type: "hold", hard: true });
		mixed.send({ type: "stop" });
		mixed.send(say("kept say after stop"));
		mixed.send({
			type: "background_result",
			items: [
				{
					id: keptJobId,
					label: "Kept job",
					status: "completed",
					text: "kept background finding",
					observed_at: now - 10,
					queued_at: now,
				},
			],
		});

		expect(await mixed.untilSettled(2_000)).toEqual({ type: "settled", says: 2, outcome: "stopped" });

		await Bun.write(release, "go");

		const tc = await mixed.nextOfType("tool_call", 30_000);
		mixed.send(toolResult(tc.id, "green"));
		const delivered = await mixed.nextOfType("background_delivered", 30_000);
		expect(delivered.ids).toEqual([keptJobId]);
		expect(await mixed.untilSettled(30_000)).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(mixed.framesOf("held")).toEqual([]);
		expect(mixed.framesOf("noted")).toEqual([]);
		expect(mixed.framesOf("error")).toEqual([]);
		const deliveredIds = mixed.framesOf("background_delivered").flatMap(f => f.ids as string[]);
		expect(deliveredIds).toEqual([keptJobId]);

		const sent = h.recorder.chatBodies.flatMap(body => body.messages).map(m => JSON.stringify(m.content));
		expect(sent.some(t => t.includes("kept say after stop"))).toBe(true);
		expect(sent.some(t => t.includes("kept background finding"))).toBe(true);
		expect(sent.some(t => t.includes("dropped say before stop"))).toBe(false);
		expect(sent.some(t => t.includes("dropped mixed note"))).toBe(false);
		expect(sent.some(t => t.includes("dropped background finding"))).toBe(false);
	}, 60_000);

	test("stop during startup preserves queued answer frames in order and delivers them before later says", async () => {
		const layout = await makeLayout();
		const preload = await writePreload(layout);
		const handleSpyPreload = await writeHandleSpyPreload(layout);
		const ready = path.join(layout.tmp, "answer-ready");
		const release = path.join(layout.tmp, "answer-release");
		const handledLog = path.join(layout.tmp, "handled.jsonl");
		h.recorder.script({ text: "after-stop-reply" });

		const creator = await h.start(
			layout,
			{ LINA_TEST_HOLD_DB_READY: ready, LINA_TEST_HOLD_DB_RELEASE: release },
			{ preload },
		);
		creator.send(openFrame(h.recorder, { session: "answer-creator" }));
		await waitForFile(ready, creator);
		await waitForInitLock(layout.engineHome);

		const peer = await h.start(layout, { LINA_TEST_HANDLED_LOG: handledLog }, { preload: handleSpyPreload });
		peer.send(openFrame(h.recorder, { session: "resume-answer-order" }));
		peer.send({ type: "masked", id: "m1", texts: ["clean"] });
		peer.send(say("one"));
		peer.send({ type: "verdict", id: "a1", verdict: "allow" });
		peer.send({ type: "stop" });
		peer.send(say("two"));

		expect(await peer.untilSettled(2_000)).toEqual({ type: "settled", says: 1, outcome: "stopped" });

		await Bun.write(release, "go");

		expect(await peer.untilSettled(30_000)).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(peer.framesOf("error")).toEqual([]);
		expect(answerOf(peer.seen).length).toBeGreaterThan(0);

		const sent = userTexts(h.recorder.chatBodies);
		expect(sent).toContain("two");
		expect(sent).not.toContain("one");

		const rawLog = await Bun.file(handledLog).text();
		const handled = rawLog
			.split("\n")
			.filter(line => line.trim().length > 0)
			.map(line => JSON.parse(line) as Record<string, string>);
		expect(handled).toEqual([
			{ type: "masked", id: "m1" },
			{ type: "verdict", id: "a1" },
			{ type: "say", text: "two" },
		]);
	}, 60_000);

	test("stopStartupQueue drops only say, retry, and note and keeps every other FollowingFrame in order", () => {
		const ack = "ack-1";
		const masked = { type: "masked" as const, id: "m1", texts: ["clean"] };
		const verdict = { type: "verdict" as const, id: "a1", verdict: "allow" as const };
		const toolRes = { type: "tool_result" as const, id: "t1", text: "ok", is_error: false };
		const counted = { type: "counted" as const, id: "u1" };
		const cont = { type: "continue" as const, id: "g1" };
		const detach = { type: "detach_accepted" as const, id: "d1" };
		const bg = {
			type: "background_result" as const,
			items: [
				{
					id: "66666666-6666-4666-8666-666666666666",
					label: "Job",
					status: "completed" as const,
					text: "done",
					observed_at: 1,
					queued_at: 2,
				},
			],
		};
		const hold = { type: "hold" as const, hard: true };
		const firstSay = { type: "say" as const, text: "s1", images: [], when: "now" as const };
		const steeredSay = { type: "say" as const, text: "s2", images: [], when: "now" as const, ack };
		const retry = { type: "retry" as const };
		const note = { type: "note" as const, note_id: "n1", text: "note text" };

		const result = stopStartupQueue([
			masked,
			firstSay,
			steeredSay,
			verdict,
			toolRes,
			retry,
			counted,
			note,
			cont,
			detach,
			bg,
			hold,
		]);
		expect(result).toEqual({
			dropped: 4,
			steeredAcks: [ack],
			kept: [masked, verdict, toolRes, counted, cont, detach, bg, hold],
		});

		expect(stopStartupQueue([masked, verdict, bg, hold])).toEqual({
			dropped: 0,
			steeredAcks: [],
			kept: [masked, verdict, bg, hold],
		});
	});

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
