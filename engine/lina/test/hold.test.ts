/**
 * `hold` and the `retry` that goes on with a reopened turn, over real frames. The core shortens a session
 * during a turn by holding the engine, ending it and reopening it on shorter lines. What it observes if
 * these break: a request that was too long goes out anyway, lines it never got, or a turn that cannot go on.
 */
import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { EngineProcess, type Frame, type Layout, makeLayout, openFrame } from "./engine-process";
import { type Recorder, startRecorder } from "./recorder";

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

const hostTool = {
	name: "search",
	description: "Searches the notes.",
	parameters: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
};
const search = { toolCall: { name: "search", arguments: { query: "build" } } };

async function open(layout: Layout, lines: readonly string[] = []): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder);
	started.push(engine);
	expect(await engine.next()).toEqual({ type: "hello", version: 1 });
	for (const line of lines) engine.send({ type: "line", line });
	engine.send(openFrame(recorder, { tools: [hostTool] }));
	return engine;
}

function say(text: string): Frame {
	return { type: "say", text, when: "now" };
}

function result(call: Frame, text: string): Frame {
	return { type: "tool_result", id: call.id, text, is_error: false };
}

/** The lines the core would hold after these frames. */
function coreLines(frames: readonly Frame[], stored: readonly string[] = []): string[] {
	const lines = [...stored];
	for (const frame of frames) {
		if (frame.type === "line") lines.push(frame.line as string);
		else if (frame.type === "rewrite") lines.splice(frame.from as number, Infinity, ...(frame.lines as string[]));
	}
	return lines;
}

/** The messages among these lines, as the core has them when the given frame arrives. */
function messagesBefore(engine: EngineProcess, frame: Frame): Array<{ role: string; text: string }> {
	return coreLines(engine.seen.slice(0, engine.seen.indexOf(frame)))
		.map(line => JSON.parse(line))
		.filter(entry => entry.type === "message")
		.map(({ message }) => ({
			role: message.role,
			text: (message.content as Array<{ text?: string }>).map(part => part.text ?? "").join(""),
		}));
}

/** A turn held where the request after its first tool round would go. */
async function heldAfterOneRound(layout: Layout): Promise<{ engine: EngineProcess; held: Frame }> {
	const engine = await open(layout);
	recorder.script(search);
	engine.send(say("is the build green?"));
	const call = await engine.nextOfType("tool_call");
	engine.send({ type: "hold" });
	engine.send(say("look at main only"));
	engine.send(result(call, "The last build passed."));
	return { engine, held: await engine.nextOfType("held") };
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
		expect(recorder.chatBodies).toHaveLength(1);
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
		expect(recorder.chatBodies).toHaveLength(2);
	}, 90_000);

	test("with no turn running is ignored, and one not reached is dropped with its turn", async () => {
		const engine = await open(await makeLayout());
		recorder.script({ text: "Yes." }, { neverEnds: "Looking" }, search, { text: "Done." });
		engine.send({ type: "hold" });
		engine.send(say("one"));
		expect((await engine.untilSettled()).outcome).toBe("completed");

		engine.send(say("two"));
		await engine.nextOfType("piece");
		engine.send({ type: "hold" });
		engine.send({ type: "stop" });
		expect((await engine.untilSettled()).outcome).toBe("stopped");

		engine.send(say("three"));
		engine.send(result(await engine.nextOfType("tool_call"), "Found."));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		expect(engine.seen.filter(frame => frame.type === "held")).toEqual([]);
		expect(recorder.chatBodies).toHaveLength(4);
	}, 90_000);

	test("waits for a background job, whose result reaches the session, before it holds", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		const command = "while [ ! -f go ]; do sleep 0.05; done; echo job-$((40+2))";
		recorder.script({ toolCall: { name: "bash", arguments: { command, async: true } } }, search);
		engine.send(say("run it"));
		const ask = await engine.nextOfType("ask");
		engine.send({ type: "hold" });
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });

		// The job runs, so the request after its round goes out.
		const call = await engine.nextOfType("tool_call");
		expect(recorder.chatBodies).toHaveLength(2);
		expect(engine.seen.filter(frame => frame.type === "held")).toEqual([]);

		await fs.writeFile(path.join(layout.project, "go"), "");
		await Bun.sleep(1_500);
		engine.send(result(call, "Found."));
		const held = await engine.nextOfType("held");
		expect(recorder.chatBodies).toHaveLength(2);
		expect(coreLines(engine.seen.slice(0, engine.seen.indexOf(held))).join("\n")).toContain("job-42");
	}, 90_000);
});

describe("retry on a reopened session", () => {
	test("goes on after a complete tool round, running no call again and adding no message", async () => {
		const layout = await makeLayout();
		const { engine, held } = await heldAfterOneRound(layout);
		const lines = coreLines(engine.seen.slice(0, engine.seen.indexOf(held)));
		engine.kill();
		await engine.exited;
		const first = recorder.chatBodies[0]!.messages;
		recorder.reset();

		const again = await open(layout, lines);
		again.send({ type: "retry" });
		expect(await again.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });

		expect(recorder.chatBodies).toHaveLength(1);
		const messages = recorder.chatBodies[0]!.messages;
		console.log(`request after a held round: ${JSON.stringify(messages)}`);
		expect(messages.slice(0, first.length)).toEqual(first);
		expect(messages.slice(first.length).map(message => message.role)).toEqual(["assistant", "tool", "user"]);
		expect(JSON.stringify(messages[first.length])).toContain("search");
		expect(JSON.stringify(messages[first.length + 1])).toContain("The last build passed.");
		expect(JSON.stringify(messages.at(-1))).toContain("look at main only");
		expect(again.seen.filter(frame => frame.type === "tool_call")).toEqual([]);
	}, 90_000);

	test("goes on after a round with no steer, asking with the call and its result last", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		recorder.script(search);
		engine.send(say("is the build green?"));
		const call = await engine.nextOfType("tool_call");
		engine.send({ type: "hold" });
		engine.send(result(call, "The last build passed."));
		const held = await engine.nextOfType("held");
		const lines = coreLines(engine.seen.slice(0, engine.seen.indexOf(held)));
		engine.kill();
		await engine.exited;
		recorder.reset();

		const again = await open(layout, lines);
		again.send({ type: "retry" });
		expect((await again.untilSettled()).outcome).toBe("completed");

		expect(recorder.chatBodies).toHaveLength(1);
		const messages = recorder.chatBodies[0]!.messages;
		console.log(`request after a bare round: ${JSON.stringify(messages)}`);
		expect(messages.map(message => message.role)).toEqual(["system", "user", "assistant", "tool"]);
	}, 90_000);

	test("sends a request that ended in a 400 again, and has nothing to run after it completes", async () => {
		const layout = await makeLayout();
		const engine = await open(layout);
		recorder.script({ status: 400, body: '{"error":{"message":"prompt is too long"}}' });
		engine.send(say("what is up"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		const lines = coreLines(engine.seen);
		engine.kill();
		await engine.exited;
		const first = recorder.chatBodies[0]!.messages;
		recorder.reset();

		const again = await open(layout, lines);
		again.send({ type: "retry" });
		expect((await again.untilSettled()).outcome).toBe("completed");
		expect(recorder.chatBodies).toHaveLength(1);
		console.log(`request after a 400: ${JSON.stringify(recorder.chatBodies[0]!.messages)}`);
		expect(recorder.chatBodies[0]!.messages).toEqual(first);

		const done = coreLines(again.seen, lines);
		again.kill();
		await again.exited;
		const last = await open(layout, done);
		last.send({ type: "retry" });
		expect(await last.untilSettled()).toMatchObject({ outcome: "failed", error: { model_call: false } });
		expect(recorder.chatBodies).toHaveLength(1);
	}, 90_000);
});
