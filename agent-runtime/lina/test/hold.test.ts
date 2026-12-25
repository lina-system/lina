/** `hold` and `retry` on a reopened session over wire frames (docs/core/engine.md). */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import {
	call,
	coreLines,
	type EngineProcess,
	type Frame,
	HOST_SEARCH,
	type Layout,
	makeLayout,
	say,
	textOf,
	toolResult,
	useHarness,
} from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const search = call("search", { query: "build" });
const open = (layout: Layout, lines: readonly string[] = [], extra: Record<string, unknown> = {}) =>
	h.open(layout, { tools: [HOST_SEARCH], ...extra }, lines);
const ROOT = "You are the build helper.";
const BG_CMD =
	"nohup sh -c 'i=0; while [ ! -f go ] && [ $i -lt 600 ]; do i=$((i+1)); sleep 0.05; done' >/dev/null 2>&1 & echo $! > sh.pid";

async function stopBg(layout: Layout): Promise<void> {
	// Write `go` and reap the detached `sh` before onTestFinished unlinks `layout.project`,
	// otherwise `sleep 0.05` wakes up after `go` is deleted and loops on an unlinked cwd.
	await fs.writeFile(path.join(layout.project, "go"), "");
	const pidText = await Bun.file(path.join(layout.project, "sh.pid")).text().catch(() => "");
	const pid = Number.parseInt(pidText.trim(), 10);
	if (!Number.isInteger(pid) || pid <= 0) return;
	try {
		process.kill(pid, "SIGTERM");
	} catch {
		return;
	}
	for (let i = 0; i < 40; i++) {
		try {
			process.kill(pid, 0);
		} catch {
			return;
		}
		await Bun.sleep(10);
	}
	try {
		process.kill(pid, "SIGKILL");
	} catch {}
}
const isLead = (body: ChatBody) =>
	body.messages
		.filter(m => m.role === "system" || m.role === "developer")
		.map(m => textOf(m.content))
		.join("\n\n") === ROOT;

function messagesBefore(engine: EngineProcess, frame: Frame) {
	return coreLines(engine.seen.slice(0, engine.seen.indexOf(frame)))
		.map(l => JSON.parse(l))
		.filter(e => e.type === "message")
		.map(({ message: m }) => ({
			role: m.role as string,
			text: (m.content as Array<{ text?: string }>).map(p => p.text ?? "").join(""),
		}));
}

async function heldAfterOneRound(layout: Layout): Promise<{ engine: EngineProcess; held: Frame }> {
	const engine = await open(layout);
	h.recorder.script(search);
	engine.send(say("is the build green?"));
	const tc = await engine.nextOfType("tool_call");
	engine.send({ type: "hold" });
	engine.send(say("look at main only"));
	engine.send(toolResult(tc.id, "The last build passed."));
	return { engine, held: await engine.nextOfType("held") };
}

async function reopenAndRetry(layout: Layout, prev: EngineProcess, lines: readonly string[]) {
	prev.kill();
	await prev.exited;
	h.recorder.reset();
	const again = await open(layout, lines);
	again.send({ type: "retry" });
	return again;
}

describe("hold", () => {
	test("says held once the round and the steer are lines, sends no request, and exits at once", async () => {
		const { engine, held } = await heldAfterOneRound(await makeLayout());
		expect(messagesBefore(engine, held)).toEqual([
			{ role: "user", text: "is the build green?" },
			{ role: "assistant", text: "" },
			{ role: "toolResult", text: "The last build passed." },
			{ role: "user", text: "look at main only" },
		]);
		await Bun.sleep(500);
		expect(h.recorder.chatBodies).toHaveLength(1);
		expect(engine.seen.slice(engine.seen.indexOf(held) + 1)).toEqual([]);
		const closed = performance.now();
		engine.endInput();
		expect(await engine.exited).toBe(0);
		const took = performance.now() - closed;
		console.log(`exit after held: ${took.toFixed(0)} ms`);
		expect(took).toBeLessThan(1_000);
	}, 90_000);

	test("a stop of a held turn settles it as stopped, and the next turn is not held", async () => {
		const { engine } = await heldAfterOneRound(await makeLayout());
		engine.send({ type: "stop" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 2, outcome: "stopped" });
		engine.send(say("again"));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(h.recorder.chatBodies).toHaveLength(2);
	}, 90_000);

	test("with no turn running is ignored, and one not reached is dropped with its turn", async () => {
		const engine = await open(await makeLayout());
		h.recorder.script({ text: "Yes." }, { neverEnds: "Looking" }, search, { text: "Done." });
		engine.send({ type: "hold" });
		engine.send(say("one"));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		engine.send(say("two"));
		await engine.nextOfType("piece");
		engine.send({ type: "hold" });
		engine.send({ type: "stop" });
		expect((await engine.untilSettled()).outcome).toBe("stopped");
		engine.send(say("three"));
		engine.send(toolResult((await engine.nextOfType("tool_call")).id, "Found."));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		expect(engine.framesOf("held")).toEqual([]);
		expect(h.recorder.chatBodies).toHaveLength(4);
	}, 90_000);

	test("does not hold while a process a command left behind still runs, and holds once it has ended", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		try {
			h.recorder.script(call("bash", { command: BG_CMD }), search);
			engine.send(say("run it"));
			const ask = await engine.nextOfType("ask");
			engine.send({ type: "hold" });
			engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
			const tc = await engine.nextOfType("tool_call");
			expect(h.recorder.chatBodies).toHaveLength(2);
			expect(engine.framesOf("held")).toEqual([]);
			await fs.writeFile(path.join(layout.project, "go"), "");
			await Bun.sleep(1_500);
			engine.send(toolResult(tc.id, "Found."));
			await engine.nextOfType("held");
			expect(h.recorder.chatBodies).toHaveLength(2);
		} finally {
			await stopBg(layout);
		}
	}, 90_000);
});

describe("retry on a reopened session", () => {
	test("goes on after a complete tool round, running no call again and adding no message", async () => {
		const layout = await makeLayout();
		const { engine, held } = await heldAfterOneRound(layout);
		const first = h.recorder.chatBodies[0]!.messages;
		const again = await reopenAndRetry(layout, engine, coreLines(engine.seen.slice(0, engine.seen.indexOf(held))));
		expect(await again.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(h.recorder.chatBodies).toHaveLength(1);
		const messages = h.recorder.chatBodies[0]!.messages;
		console.log(`request after a held round: ${JSON.stringify(messages)}`);
		expect(messages.slice(0, first.length)).toEqual(first);
		expect(messages.slice(first.length).map(m => m.role)).toEqual(["assistant", "tool", "user"]);
		expect(JSON.stringify(messages[first.length])).toContain("search");
		expect(JSON.stringify(messages[first.length + 1])).toContain("The last build passed.");
		expect(JSON.stringify(messages.at(-1))).toContain("look at main only");
		expect(again.framesOf("tool_call")).toEqual([]);
	}, 90_000);

	test("goes on after a round with no steer, asking with the call and its result last", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		h.recorder.script(search);
		engine.send(say("is the build green?"));
		const tc = await engine.nextOfType("tool_call");
		engine.send({ type: "hold" });
		engine.send(toolResult(tc.id, "The last build passed."));
		const held = await engine.nextOfType("held");
		const again = await reopenAndRetry(layout, engine, coreLines(engine.seen.slice(0, engine.seen.indexOf(held))));
		expect((await again.untilSettled()).outcome).toBe("completed");
		expect(h.recorder.chatBodies).toHaveLength(1);
		const messages = h.recorder.chatBodies[0]!.messages;
		console.log(`request after a bare round: ${JSON.stringify(messages)}`);
		expect(messages.map(m => m.role)).toEqual(["system", "user", "assistant", "tool"]);
	}, 90_000);

	test("sends a request that ended in a 400 again, and has nothing to run after it completes", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		h.recorder.script({ status: 400, body: '{"error":{"message":"prompt is too long"}}' });
		engine.send(say("what is up"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		const lines = coreLines(engine.seen);
		const first = h.recorder.chatBodies[0]!.messages;
		const again = await reopenAndRetry(layout, engine, lines);
		expect((await again.untilSettled()).outcome).toBe("completed");
		expect(h.recorder.chatBodies).toHaveLength(1);
		console.log(`request after a 400: ${JSON.stringify(h.recorder.chatBodies[0]!.messages)}`);
		expect(h.recorder.chatBodies[0]!.messages).toEqual(first);
		const last = await reopenAndRetry(layout, again, coreLines(again.seen, lines));
		expect(await last.untilSettled()).toMatchObject({ outcome: "failed", error: { model_call: false } });
		expect(h.recorder.chatBodies).toHaveLength(0);
	}, 90_000);
});

describe("round_limit", () => {
	test("the session's requests stop at the limit: settled as round_limit with no error, and no request after it", async () => {
		const engine = await open(await makeLayout(), [], { round_limit: 2 });
		h.recorder.script(search, search, search, { text: "Done." });
		engine.send(say("is the build green?"));
		engine.send(toolResult((await engine.nextOfType("tool_call")).id, "Found."));
		engine.send(toolResult((await engine.nextOfType("tool_call")).id, "Found."));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "round_limit" });
		await Bun.sleep(500);
		expect(h.recorder.chatBodies).toHaveLength(2);
		expect(engine.framesOf("tool_call")).toHaveLength(2);
		expect(engine.framesOf("usage")).toHaveLength(2);
	}, 90_000);

	test("a later say of the session settles as round_limit at once, with no request", async () => {
		const engine = await open(await makeLayout(), [], { round_limit: 1 });
		h.recorder.script(search, { text: "Done." });
		engine.send(say("is the build green?"));
		engine.send(toolResult((await engine.nextOfType("tool_call")).id, "Found."));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "round_limit" });
		engine.send(say("and now?"));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "round_limit" });
		await Bun.sleep(500);
		expect(h.recorder.chatBodies).toHaveLength(1);
	}, 90_000);

	test("a retry's request is a round: the request after a failed one is the last the limit allows", async () => {
		const engine = await open(await makeLayout(), [], { round_limit: 2 });
		h.recorder.script({ status: 400, body: '{"error":{"message":"prompt is too long"}}' }, search, { text: "Done." });
		engine.send(say("what is up"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		engine.send({ type: "retry" });
		engine.send(toolResult((await engine.nextOfType("tool_call")).id, "Found."));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "round_limit" });
		await Bun.sleep(500);
		expect(h.recorder.chatBodies).toHaveLength(2);
	}, 90_000);

	test("a retry after the limit sends no request", async () => {
		const engine = await open(await makeLayout(), [], { round_limit: 1 });
		h.recorder.script({ status: 400, body: '{"error":{"message":"prompt is too long"}}' }, { text: "Done." });
		engine.send(say("what is up"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		engine.send({ type: "retry" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "round_limit" });
		await Bun.sleep(500);
		expect(h.recorder.chatBodies).toHaveLength(1);
	}, 90_000);

	test("a subagent's requests are not rounds of the session", async () => {
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.txt"), "The notes.\n");
		const engine = await open(layout, [], { round_limit: 2 });
		const task = call("task", {
			context: "Check the build.",
			tasks: [{ task: "Look A.", solutionSpace: "one look", name: "A" }],
		});
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(task, { text: "Done." });
		h.recorder.otherwise(body =>
			body.messages.filter(m => m.role === "tool").length < 3
				? call("read", { path: "notes.txt" })
				: { text: "Looked." },
		);
		engine.send(say("Check the build."));
		const { settled } = await engine.driveTurn({ onCall: f => toolResult(f.id, "Found.") });
		expect(settled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		const leads = h.recorder.chatBodies.filter(isLead);
		expect(leads).toHaveLength(2);
		expect(h.recorder.chatBodies.length - leads.length).toBeGreaterThan(2);
	}, 120_000);

	test("with no limit the turn goes on through every round", async () => {
		const engine = await open(await makeLayout());
		h.recorder.script(search, search, search, { text: "Done." });
		engine.send(say("is the build green?"));
		const { settled } = await engine.driveTurn({ onCall: f => toolResult(f.id, "Found.") });
		expect(settled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(h.recorder.chatBodies).toHaveLength(4);
	}, 90_000);
});

describe("result gate", () => {
	test("a gated tool_result waits for continue before sending the next model request", async () => {
		const engine = await open(await makeLayout());
		h.recorder.script(search, { text: "Done." });
		engine.send(say("is the build green?"));
		const tc = await engine.nextOfType("tool_call");
		engine.send({ ...toolResult(tc.id, "The last build passed."), gate: true });
		await engine.nextOfType("line");
		await Bun.sleep(400);
		expect(h.recorder.chatBodies).toHaveLength(1);
		engine.send({ type: "continue", id: tc.id });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(h.recorder.chatBodies).toHaveLength(2);
	}, 90_000);

	test("hold releases a gated tool_result without sending the next model request", async () => {
		const engine = await open(await makeLayout());
		h.recorder.script(search, { text: "Never sent." });
		engine.send(say("is the build green?"));
		const tc = await engine.nextOfType("tool_call");
		engine.send({ ...toolResult(tc.id, "Stale fact."), gate: true });
		await engine.nextOfType("line");
		await Bun.sleep(300);
		expect(h.recorder.chatBodies).toHaveLength(1);
		engine.send({ type: "hold" });
		await engine.nextOfType("held");
		await Bun.sleep(300);
		expect(h.recorder.chatBodies).toHaveLength(1);
	}, 90_000);

	test("a gated verdict holds the request after the call's result, until continue or hold", async () => {
		const engine = await open(await makeLayout());
		h.recorder.script(call("bash", { command: "true" }), call("bash", { command: "echo again" }), { text: "Never sent." });
		engine.send(say("run it twice"));
		const first = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: first.id, verdict: "allow", gate: true });
		engine.send({ type: "continue", id: first.id });
		const second = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: second.id, verdict: "allow", gate: true });
		let line: Frame;
		do line = await engine.nextOfType("line");
		while (JSON.parse(line.line as string).message?.role !== "toolResult" || !(line.line as string).includes("again"));
		// Without the gate the third request is on its way before this frame arrives.
		engine.send({ type: "hold" });
		await engine.nextOfType("held");
		expect(h.recorder.chatBodies).toHaveLength(2);
	}, 90_000);

	test("hold on a gated tool_result stops continuation even while a background process runs", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		h.recorder.script(call("bash", { command: BG_CMD }), search, { text: "Never sent." });
		engine.send(say("run and search"));
		const ask = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		const tc = await engine.nextOfType("tool_call");
		engine.send({ ...toolResult(tc.id, "Stale fact."), gate: true });
		await engine.nextOfType("line");
		await Bun.sleep(300);
		expect(h.recorder.chatBodies).toHaveLength(2);
		engine.send({ type: "hold" });
		try {
			await engine.nextOfType("held");
			await Bun.sleep(300);
			expect(h.recorder.chatBodies).toHaveLength(2);
		} finally {
			await stopBg(layout);
		}
	}, 90_000);

	test("a hard hold stops continuation immediately even while a background process runs without a result gate", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		h.recorder.script(call("bash", { command: BG_CMD }), search, { text: "Never sent." });
		engine.send(say("run and search"));
		const ask = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		const tc = await engine.nextOfType("tool_call");
		expect(h.recorder.chatBodies).toHaveLength(2);
		engine.send({ type: "hold", hard: true });
		engine.send(toolResult(tc.id, "Stale fact."));
		try {
			await engine.nextOfType("held");
			await Bun.sleep(300);
			expect(h.recorder.chatBodies).toHaveLength(2);
		} finally {
			await stopBg(layout);
		}
	}, 90_000);

	test("a gated tool_result received while a soft hold is armed still waits for continue", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		h.recorder.script(call("bash", { command: BG_CMD }), search, { text: "After continue." });
		engine.send(say("run and search"));
		const ask = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		const tc = await engine.nextOfType("tool_call");
		try {
			engine.send({ type: "hold" });
			engine.send({ ...toolResult(tc.id, "Fresh fact."), gate: true });
			await engine.nextOfType("line");
			await Bun.sleep(300);
			expect(h.recorder.chatBodies).toHaveLength(2);
			engine.send({ type: "continue", id: tc.id });
			expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
			expect(h.recorder.chatBodies).toHaveLength(3);
		} finally {
			await stopBg(layout);
		}
	}, 90_000);
});
