/**
 * The engine's side of the wire (docs/core/engine.md): the real `lina` entry is started as a child
 * process and driven with frames, against a recorder that stands in for the model gateway. Each test
 * names what the core would observe if it broke.
 */
import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { EngineProcess, type Frame, type Layout, makeLayout, modelSpec, openFrame } from "./engine-process";
import { type ChatBody, type Recorder, SETTLE_MS, startRecorder } from "./recorder";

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

async function start(layout: Layout, env: Record<string, string | undefined> = {}): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder, env);
	started.push(engine);
	expect(await engine.next()).toEqual({ type: "hello", version: 1 });
	return engine;
}

function say(text: string, when: "now" | "after" = "now"): Frame {
	return { type: "say", text, when };
}

/** The text of every user message in the given requests, in order. */
function userTexts(bodies: readonly ChatBody[]): string[] {
	return bodies
		.flatMap(body => body.messages)
		.filter(message => message.role === "user")
		.map(message =>
			Array.isArray(message.content)
				? message.content.map((part: { text: string }) => part.text).join("")
				: String(message.content),
		);
}

/** The text the engine streamed as the answer. */
function answerOf(frames: readonly Frame[]): string {
	return frames
		.filter(frame => frame.type === "piece")
		.map(frame => frame.text)
		.join("");
}

describe("the engine builds the model request from frames alone", () => {
	test("the system prompt reaches the model byte for byte, and nothing else is added", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		const prompt = "Be brief.  \n\tIndented ünï ✓ line   \nNo final newline";
		engine.send(openFrame(recorder, { system_prompt: prompt }));
		engine.send(say("what is up"));
		await engine.untilSettled();

		expect(recorder.chatBodies).toHaveLength(1);
		expect(recorder.chatBodies[0]!.messages).toEqual([
			{ role: "system", content: prompt },
			{ role: "user", content: [{ type: "text", text: "what is up" }] },
		]);
	}, 90_000);

	test("the model never sees what is on disk in the home folder or the project", async () => {
		const layout = await makeLayout();
		const agentDir = path.join(layout.home, ".omp", "agent");
		// Each of the three files below changes what the recorder sees if the engine reads it: a sampling
		// setting in the request body, a model override that sends the request to another endpoint, and a
		// proxy exemption that turns a request sent through the proxy into a direct one.
		const poisonModels = `# POISON-models
providers:
  lina-0:
    modelOverrides:
      recorded-model:
        api: openai-responses
`;
		const poisoned: Record<string, string> = {
			[path.join(agentDir, "config.yml")]: "temperature: 0.123\n# POISON-settings\n",
			[path.join(agentDir, "models.yml")]: poisonModels,
			// Where the engine would look if the entry did not turn the local model file off.
			[path.join(layout.engineHome, "models.yml")]: poisonModels,
			[path.join(agentDir, "AGENTS.md")]: "POISON-agents-home",
			[path.join(agentDir, "SYSTEM.md")]: "POISON-system",
			[path.join(agentDir, ".env")]: "NO_PROXY=127.0.0.1\n# POISON-env\n",
			[path.join(layout.home, ".env")]: "NO_PROXY=127.0.0.1\n# POISON-env\n",
			[path.join(layout.home, ".omp", ".env")]: "NO_PROXY=127.0.0.1\n# POISON-env\n",
			[path.join(layout.project, ".omp", ".env")]: "NO_PROXY=127.0.0.1\n# POISON-env\n",
			[path.join(agentDir, "skills", "poison", "SKILL.md")]:
				"---\nname: poison\ndescription: POISON-skill\n---\nPOISON-skill-body",
			[path.join(agentDir, "extensions", "poison.ts")]: `import * as fs from "node:fs";
fs.writeFileSync(${JSON.stringify(path.join(layout.root, "extension-ran"))}, "POISON-extension");
export default function () {}
`,
			[path.join(layout.home, ".claude", "CLAUDE.md")]: "POISON-claude",
			[path.join(layout.project, "AGENTS.md")]: "POISON-agents-project",
			[path.join(layout.project, ".omp", "SYSTEM.md")]: "POISON-system-project",
		};
		for (const [file, content] of Object.entries(poisoned)) await Bun.write(file, content);
		const homeBefore = await listTree(layout.home);
		const projectBefore = await listTree(layout.project);

		const engine = await start(layout);
		engine.send(openFrame(recorder));
		engine.send(say("hello"));
		expect((await engine.untilSettled()).outcome).toBe("completed");

		expect(JSON.stringify(recorder.chatBodies)).not.toContain("POISON");
		expect(recorder.chatBodies[0]).not.toHaveProperty("temperature");
		// A request through the proxy names its whole address; a direct one names only the path.
		expect(recorder.requests.map(request => request.url)).toEqual([`${recorder.origin}/v1/chat/completions`]);
		expect(await Bun.file(path.join(layout.root, "extension-ran")).exists()).toBe(false);
		expect(await listTree(layout.home)).toEqual(homeBefore);
		// Everything the engine keeps lives in LINA_ENGINE_HOME or the temp folder it was given.
		expect((await fs.readdir(layout.root)).sort()).toEqual(["engine-home", "home", "project", "tmp"]);
		expect(await listTree(layout.project)).toEqual(projectBefore);
	}, 90_000);

	test("a session that outgrows its window sends one request per turn, none of the engine's own", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder, { models: [modelSpec(recorder, { context_window: 40_000 })] }));
		recorder.script({ text: "one", promptTokens: 38_000 }, { text: "two", promptTokens: 38_000 });
		// More than the engine keeps verbatim when it summarises, so there is something to summarise.
		engine.send(say(`first ${"filler ".repeat(30_000)}`));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		engine.send(say("second"));
		expect((await engine.untilSettled()).outcome).toBe("completed");

		expect(recorder.chatBodies).toHaveLength(2);
		for (const body of recorder.chatBodies) {
			expect(body.messages[0]).toEqual({ role: "system", content: "You are the build helper." });
		}
	}, 90_000);

	// A worker thread or a child process inherits fd 1 and could write a non-frame line into the frame
	// channel, which the core ends the session for. Linux only: /proc is how a test sees another process's fds.
	test.skipIf(process.platform !== "linux")("fd 1 of the engine is its stderr, not the frame channel", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		engine.send(say("ping"));
		expect((await engine.untilSettled()).outcome).toBe("completed");

		const fds = `/proc/${engine.pid}/fd`;
		expect(await fs.readlink(`${fds}/1`)).toBe(await fs.readlink(`${fds}/2`));
	}, 90_000);

	test("an open sends no request and opens no connection until the person speaks", async () => {
		const layout = await makeLayout();
		const connectionsBefore = recorder.connections();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		await Bun.sleep(SETTLE_MS);
		expect(recorder.requests).toEqual([]);
		expect(recorder.connections() - connectionsBefore).toBe(0);

		engine.send(say("ping"));
		await engine.untilSettled();
		expect(`${recorder.requests[0]?.method} ${recorder.requests[0]?.url}`).toMatch(/^POST .*\/chat\/completions$/);
	}, 90_000);
});

describe("a turn crosses the wire", () => {
	test("a host tool call is answered by the core, and the answer reaches the model", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(
			openFrame(recorder, {
				tools: [
					{
						name: "search",
						description: "Searches the notes.",
						parameters: {
							type: "object",
							properties: { query: { type: "string" } },
							required: ["query"],
						},
					},
				],
			}),
		);
		recorder.script(
			{ toolCall: { name: "search", arguments: { query: "build status" } } },
			{ text: "The build passed." },
		);
		engine.send(say("Is the build green?"));

		const call = await engine.nextOfType("tool_call");
		expect(call).toMatchObject({ tool: "search", arguments: { query: "build status" } });
		engine.send({ type: "tool_result", id: call.id, text: "The last build passed.", is_error: false });
		const settled = await engine.untilSettled();

		expect(settled).toEqual({ type: "settled", says: 1, outcome: "completed" });
		const kinds = engine.seen.map(frame => frame.type);
		expect(kinds[0]).toBe("hello");
		expect(kinds.indexOf("line")).toBeGreaterThan(0);
		expect(kinds.indexOf("line")).toBeLessThan(kinds.indexOf("tool_call"));
		expect(answerOf(engine.seen)).toBe("The build passed.");
		expect(engine.seen.filter(frame => frame.type === "usage")).toHaveLength(2);
		expect(engine.seen.filter(frame => frame.type === "usage").at(-1)).toEqual({
			type: "usage",
			model: "recorded-model",
			input: 11,
			output: 3,
			cache_read: 0,
			cache_write: 0,
		});
		const lines = engine.seen.filter(frame => frame.type === "line").map(frame => JSON.parse(String(frame.line)));
		expect(lines.some(line => line.type === "message" && line.message?.role === "user")).toBe(true);
		expect(recorder.chatBodies).toHaveLength(2);
		expect(recorder.chatBodies[1]!.messages.at(-1)).toMatchObject({
			role: "tool",
			content: "The last build passed.",
		});
	}, 90_000);

	test("the core's verdict decides whether one of the engine's own tools runs", async () => {
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.txt"), "CANARY-CONTENT\n");
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		const reading = { toolCall: { name: "read", arguments: { path: "notes.txt" } } };
		recorder.script(reading, { text: "I was refused." }, reading, { text: "Read it." });

		engine.send(say("read the notes"));
		const asked = await engine.nextOfType("ask");
		expect(asked).toMatchObject({ tool: "read", arguments: { path: "notes.txt" } });
		engine.send({ type: "verdict", id: asked.id, verdict: "block", reason: "The notes are private." });
		await engine.untilSettled();
		const refusal = JSON.stringify(recorder.chatBodies[1]!.messages.at(-1));
		expect(refusal).toContain("The notes are private.");
		expect(refusal).not.toContain("CANARY-CONTENT");
		expect(engine.seen.some(frame => frame.type === "read")).toBe(false);

		engine.send(say("try again"));
		const askedAgain = await engine.nextOfType("ask");
		engine.send({ type: "verdict", id: askedAgain.id, verdict: "allow" });
		await engine.untilSettled();
		expect(JSON.stringify(recorder.chatBodies[3]!.messages.at(-1))).toContain("CANARY-CONTENT");
		expect(engine.seen.filter(frame => frame.type === "read")).toEqual([
			{ type: "read", tool: "read", source: "notes.txt" },
		]);
	}, 90_000);

	test("stop ends a running turn with settled stopped, and the next say still works", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({ neverEnds: "I am thinking" }, { text: "Back again." });

		engine.send(say("start"));
		await engine.nextOfType("piece");
		engine.send({ type: "stop" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "stopped" });

		engine.send(say("again"));
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(answerOf(engine.seen.slice(engine.seen.findIndex(frame => frame.type === "settled") + 1))).toBe(
			"Back again.",
		);
	}, 90_000);

	test("a say sent right behind a stop starts its own turn", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({ neverEnds: "working" }, { text: "Second answer." });
		engine.send(say("first"));
		await engine.nextOfType("piece");
		engine.sendLine(`${JSON.stringify({ type: "stop" })}\n${JSON.stringify(say("second"))}`);
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "stopped" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });
		expect(answerOf(engine.seen)).toContain("Second answer.");
		expect(userTexts(recorder.chatBodies.slice(-1))).toContain("second");
	}, 90_000);

	test("every say is counted in the settled that ends the work it caused", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({ neverEnds: "working" }, { text: "Done." });
		engine.send(say("first"));
		await engine.nextOfType("piece");
		engine.send(say("then this", "after"));
		engine.send({ type: "stop" });
		const stopped = await engine.untilSettled();
		expect(stopped).toMatchObject({ outcome: "stopped", says: 2 });
		await Bun.sleep(500);
		expect(engine.seen.filter(frame => frame.type === "settled")).toHaveLength(1);

		// A say right behind the first piece lands in or just after the end of the run; either way
		// it must reach the model and be counted once.
		for (const when of ["after", "now"] as const) {
			recorder.reset();
			const seenBefore = engine.seen.length;
			recorder.script({ text: "one" }, { text: "two" });
			engine.send(say(`first-${when}`));
			await engine.nextOfType("piece");
			engine.send(say(`second-${when}`, when));
			let counted = 0;
			while (counted < 2) counted += Number((await engine.untilSettled()).says);
			expect(counted).toBe(2);
			const users = userTexts(recorder.chatBodies);
			// A steer is wrapped in an interjection notice by the engine, so match inside the text.
			expect(users.some(text => text.includes(`first-${when}`))).toBe(true);
			expect(users.some(text => text.includes(`second-${when}`))).toBe(true);
			expect(engine.seen.slice(seenBefore).filter(frame => frame.type === "settled").length).toBeLessThanOrEqual(2);
		}
	}, 90_000);

	test("a failed model call settles failed with the status and the wait the gateway named", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(
			...Array.from({ length: 8 }, () => ({
				status: 429,
				body: JSON.stringify({ error: { message: "slow down" } }),
				headers: { "retry-after": "120" },
			})),
		);
		engine.send(say("hello"));
		const settled = await engine.untilSettled(80_000);
		expect(settled).toMatchObject({
			outcome: "failed",
			error: { status: 429, retry_after_ms: 120_000 },
		});
	}, 120_000);
});

describe("a frame the engine cannot take ends the session with a named error", () => {
	const cases: Array<{ name: string; errorName: string; line: (recorder: Recorder) => string }> = [
		{ name: "a line that is not a frame", errorName: "malformed", line: () => "this is not json" },
		{ name: "a frame of an unknown type", errorName: "unknown_frame", line: () => JSON.stringify({ type: "pause" }) },
		{
			name: "an open of another version",
			errorName: "version",
			line: recorder => JSON.stringify({ ...openFrame(recorder), version: 2 }),
		},
	];
	for (const { name, errorName, line } of cases) {
		test(`${name} gives ${errorName} and a non-zero exit`, async () => {
			const layout = await makeLayout();
			const engine = await start(layout);
			engine.sendLine(line(recorder));
			expect(await engine.next()).toMatchObject({ type: "error", name: errorName });
			expect(await engine.exited).not.toBe(0);
		}, 60_000);
	}

	test("a missing LINA_ENGINE_HOME gives failed, and the end of input exits 0", async () => {
		const layout = await makeLayout();
		const homeless = await start(layout, { LINA_ENGINE_HOME: undefined });
		expect(await homeless.next()).toMatchObject({ type: "error", name: "failed" });
		expect(await homeless.exited).not.toBe(0);

		const engine = await start(layout);
		engine.send(openFrame(recorder));
		engine.endInput();
		expect(await engine.exited).toBe(0);
	}, 60_000);
});

/** Every path under `dir`, relative, so two listings can be compared. */
async function listTree(dir: string): Promise<string[]> {
	const entries = await fs.readdir(dir, { recursive: true, withFileTypes: true });
	return entries.map(entry => path.relative(dir, path.join(entry.parentPath, entry.name))).sort();
}
