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
import { ambientSeeds, type SeededLayout, writeSeeds } from "./seeds";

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

async function start(
	layout: Layout,
	env: Record<string, string | undefined> = {},
	options?: { preload?: string },
): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder, env, options);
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

/** The ids of the tool calls the session's lines carry: the model's own. */
function calledIn(frames: readonly Frame[]): string[] {
	return frames
		.filter(frame => frame.type === "line")
		.map(frame => JSON.parse(String(frame.line)))
		.filter(line => line.message?.role === "assistant")
		.flatMap(line => line.message.content)
		.filter(part => part.type === "toolCall")
		.map(part => part.id);
}

/** What one run of the scripted conversation left behind for the core and for the folders. */
interface Conversation {
	bodies: ChatBody[];
	/** `METHOD path` of each request the recorder saw. */
	requests: string[];
	/** The frames that carry decisions, without the session lines. */
	frames: Frame[];
	settled: unknown[];
	/** Tokens of the seeds that ran code. */
	ran: string[];
	treeBefore: string[];
	treeAfter: string[];
}

const hostTool = {
	name: "search",
	description: "Searches the notes.",
	parameters: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
};

/**
 * A host tool call, one of the engine's own tools, a task for the bundled agent that starts a session of
 * its own, a task for every agent a seed defines, and then each slash command and prompt template a seed
 * defines, so that a request follows each kind of call.
 */
async function converse(seed: boolean): Promise<Conversation> {
	recorder.reset();
	const base = await makeLayout();
	const layout: SeededLayout = { ...base, markers: path.join(base.root, "markers") };
	await fs.mkdir(layout.markers);
	await Bun.write(path.join(layout.project, "notes.txt"), "The notes.\n");
	const seeds = ambientSeeds(layout);
	if (seed) await writeSeeds(seeds);
	const treeBefore = await listTree(layout.root, ["engine-home", "tmp"]);

	const agents = seeds.filter(entry => entry.id.endsWith("/agents")).map(entry => entry.token);
	const commands = seeds.filter(entry => /(commands|prompts|plugin)/.test(entry.id)).map(entry => entry.token);
	const engine = await start(layout);
	engine.send(openFrame(recorder, { tools: [hostTool] }));
	const taskCall = (prefix: string, names: Array<string | undefined>) => ({
		toolCall: {
			name: "task",
			arguments: {
				context: "Check the build.",
				// A name of its own, since the engine invents a different one on each run.
				tasks: names.map((agent, index) => ({
					task: "Look.",
					solutionSpace: "one look",
					name: `Look${prefix}${index}`,
					...(agent ? { agent } : {}),
				})),
			},
		},
	});
	recorder.scriptOnlyFor("You are the build helper.");
	recorder.script(
		{ toolCall: { name: "search", arguments: { query: "build status" } } },
		{ toolCall: { name: "read", arguments: { path: "notes.txt" } } },
		taskCall("Bundled", [undefined]),
		{ toolCall: { name: "wait", arguments: {} } },
		taskCall("Seeded", agents),
		{ toolCall: { name: "wait", arguments: {} } },
		{ text: "Done." },
	);
	const settled: unknown[] = [];
	for (const text of ["Is the build green?", ...commands.map(command => `/${command} now`)]) {
		engine.send(say(text));
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "tool_call") {
				engine.send({ type: "tool_result", id: frame.id, text: "The last build passed.", is_error: false });
			} else if (frame.type === "ask") {
				engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
			} else if (frame.type === "settled") {
				settled.push(frame.outcome);
				break;
			}
		}
	}
	engine.kill();
	await engine.exited;

	const root = new RegExp(layout.root.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "g");
	// The engine reports how long a subagent ran.
	const duration = /duration=\\"\d+ms\\"/g;
	const unrooted = <T>(value: T): T =>
		JSON.parse(JSON.stringify(value).replace(root, "<root>").replace(duration, 'duration=\\"<n>ms\\"')) as T;
	const decisions = new Set(["tool_call", "ask", "read", "settled", "error"]);
	const conversation = {
		bodies: unrooted(recorder.chatBodies.slice()),
		requests: recorder.requests.map(request => `${request.method} ${request.url}`),
		frames: unrooted(engine.seen.filter(frame => decisions.has(frame.type))),
		settled,
		ran: (await fs.readdir(layout.markers)).sort(),
		treeBefore,
		treeAfter: await listTree(layout.root, ["engine-home", "tmp"]),
	};
	await fs.rm(layout.root, { recursive: true, force: true });
	return conversation;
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

	test("the model is sent the same requests whatever is on disk in the home folder, the engine home and the project", async () => {
		// One scripted conversation, run twice through the real entry: once where nothing exists and once
		// where everything the engine could discover does. A file the engine read would change a request
		// body, add or remove a request, or run code, and any of the three is a difference here.
		const bare = await converse(false);
		const seeded = await converse(true);

		expect(bare.settled).toEqual(Array(bare.settled.length).fill("completed"));
		expect(seeded.settled).toEqual(bare.settled);
		// The conversation reaches the model after a host tool, one of the engine's own tools and a task.
		expect(bare.bodies.length).toBeGreaterThan(4);
		expect(seeded.bodies).toEqual(bare.bodies);
		// A request through the proxy names its whole address; a direct one names only the path.
		expect(seeded.requests).toEqual(bare.requests);
		expect(new Set(bare.requests)).toEqual(new Set([`POST ${recorder.origin}/v1/chat/completions`]));
		expect(seeded.frames).toEqual(bare.frames);
		expect(seeded.ran).toEqual([]);
		// Nothing the engine kept is outside LINA_ENGINE_HOME and the temp folder it was given.
		expect(seeded.treeAfter).toEqual(seeded.treeBefore);
		expect(bare.treeAfter).toEqual(bare.treeBefore);
	}, 300_000);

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

	// The core names the turn's effort; the model is asked at that effort, and `none` is sent as `none`, which turns reasoning off.
	for (const effort of ["low", "medium", "none"]) {
		test(`a session opened at ${effort} asks the model at ${effort}`, async () => {
			const layout = await makeLayout();
			const engine = await start(layout);
			engine.send(openFrame(recorder, { models: [modelSpec(recorder, { reasoning: true })], effort }));
			engine.send(say("ping"));
			expect((await engine.untilSettled()).outcome).toBe("completed");

			expect(recorder.chatBodies).toHaveLength(1);
			expect(recorder.chatBodies[0]!.reasoning_effort).toBe(effort);
		}, 90_000);
	}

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
	// A tool the engine only lets the model discover is named by the engine's own system prompt, which the core's
	// replaces: a host tool the request does not hold is one the model never hears of.
	test("the model request offers every host tool of the open", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		const names = ["artifact", "clarify", "open", "plan", "remember", "search", "todo_open"];
		engine.send(openFrame(recorder, { tools: names.map(name => ({ ...hostTool, name })) }));
		engine.send(say("what is up"));
		await engine.untilSettled();

		const offered = (recorder.chatBodies[0]!.tools as Array<{ function: { name: string } }>).map(
			tool => tool.function.name,
		);
		expect(offered).toEqual(expect.arrayContaining(names));
	}, 90_000);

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
			started_at: expect.any(Number),
			duration_ms: expect.any(Number),
			first_token_ms: expect.any(Number),
			failed: false,
		});
		const lines = engine.seen.filter(frame => frame.type === "line").map(frame => JSON.parse(String(frame.line)));
		expect(lines.some(line => line.type === "message" && line.message?.role === "user")).toBe(true);
		expect(call.call).toBe(calledIn(engine.seen)[0]);
		expect(recorder.chatBodies).toHaveLength(2);
		expect(recorder.chatBodies[1]!.messages.at(-1)).toMatchObject({
			role: "tool",
			content: "The last build passed.",
		});
	}, 90_000);

	// The core refuses what a tool's schema does not allow. A call that reached it with the argument taken out would
	// run as if the model had never sent it.
	test("an argument a host tool's schema does not allow is refused by name, and the call never runs without it", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		const parameters = {
			type: "object",
			additionalProperties: false,
			properties: {
				query: { type: "string" },
				needs: { type: "object", additionalProperties: false, properties: { os: { type: "string" } } },
			},
			required: ["query"],
		};
		engine.send(openFrame(recorder, { tools: [{ name: "search", description: "Searches the notes.", parameters }] }));
		recorder.script(
			{ toolCall: { name: "search", arguments: { query: "build status", needs: { cpus: 8 } } } },
			{ toolCall: { name: "search", arguments: { query: "build status", depth: 2 } } },
			{ text: "Both were refused." },
		);
		engine.send(say("Is the build green?"));
		const reached: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type !== "tool_call") continue;
			reached.push(frame);
			engine.send({ type: "tool_result", id: frame.id, text: "The last build passed.", is_error: false });
		}

		expect(reached).toEqual([]);
		const refusals = recorder.chatBodies[2]!.messages
			.filter(message => message.role === "tool")
			.map(message => String(message.content));
		expect(refusals).toHaveLength(2);
		expect(refusals[0]).toContain("cpus");
		expect(refusals[1]).toContain("depth");
	}, 90_000);

	test("a host tool call waits for the command before it in its reply, and not for another host tool call", async () => {
		// What the core would observe if it broke: a `tool_call` frame before the command that writes what the call reads
		// (lina#340), or the second of two host calls held back until the first has its result.
		const layout = await makeLayout();
		const engine = await start(layout);
		const marker = path.join(layout.project, "written.txt");
		const search = { name: "search", arguments: { query: "build status" } };
		engine.send(
			openFrame(recorder, {
				tools: [{ name: "search", description: "Searches.", parameters: { type: "object", properties: { query: { type: "string" } } } }],
			}),
		);
		recorder.script(
			{ parts: [{ toolCall: { name: "bash", arguments: { command: `sleep 1; echo done > ${marker}` } } }, { toolCall: search }] },
			{ parts: [{ toolCall: search }, { toolCall: search }] },
			{ text: "Done." },
		);
		engine.send(say("look it up"));
		const written: boolean[] = [];
		const held: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type === "ask") engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
			if (frame.type !== "tool_call") continue;
			if (recorder.chatBodies.length === 1) {
				written.push(await Bun.file(marker).exists());
				engine.send({ type: "tool_result", id: frame.id, text: "ok", is_error: false });
				continue;
			}
			// Both calls of the second reply must have left before either has a result.
			held.push(frame);
			if (held.length === 2) {
				for (const call of held) engine.send({ type: "tool_result", id: call.id, text: "ok", is_error: false });
			}
		}
		expect(written).toEqual([true]);
		expect(held).toHaveLength(2);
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
		expect([asked.call, askedAgain.call]).toEqual(calledIn(engine.seen));
		expect(JSON.stringify(recorder.chatBodies[3]!.messages.at(-1))).toContain("CANARY-CONTENT");
		expect(engine.seen.filter(frame => frame.type === "read")).toEqual([
			{
				type: "read",
				tool: "read",
				call: expect.any(String),
				kind: "file",
				source: path.join(layout.project, "notes.txt"),
				text: "CANARY-CONTENT\n",
			},
		]);
	}, 90_000);

	test("a read frame carries only what the tool held, and the digest of what is too large to keep", async () => {
		// What the core would observe if it broke: a source with lines the tool never read, or a frame too long to send.
		const layout = await makeLayout();
		// Above the 4 MiB the tool buffers whole.
		const large = Array.from({ length: 200_000 }, (_, n) => `entry ${n + 1} of a long log`).join("\n");
		await Bun.write(path.join(layout.project, "long.txt"), large);
		// Bytes that are no UTF-8 decode to three bytes each, which takes 3 MiB past the 8 MiB the core keeps whole.
		await Bun.write(path.join(layout.project, "blob.txt"), Buffer.alloc(3 * 1024 * 1024, 0xff));
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		const read = (file: string) => ({ toolCall: { name: "read", arguments: { path: file } } });
		recorder.script(
			read("long.txt:3-4"),
			read("long.txt:5-6,1000-1001"),
			// Past the end: the tool shows no line, only a notice to the model.
			read("long.txt:900000-900001"),
			read("blob.txt:raw"),
			{ text: "Read them." },
		);

		engine.send(say("read them"));
		for (const _ of [1, 2, 3, 4]) {
			const asked = await engine.nextOfType("ask");
			engine.send({ type: "verdict", id: asked.id, verdict: "allow" });
		}
		await engine.untilSettled();

		const [part, ranges, blob, ...more] = engine.seen.filter(frame => frame.type === "read");
		expect(more).toEqual([]);
		expect(part!.text).toContain("entry 3 of a long log");
		expect(part!.text).not.toContain("entry 1000 of a long log");
		// The lines shown, without the header and line numbers the model reads.
		expect(ranges!.text).toBe([5, 6, 1000, 1001].map(n => `entry ${n} of a long log`).join("\n"));
		const stored = "\ufffd".repeat(3 * 1024 * 1024);
		expect(blob).toMatchObject({
			sha256: new Bun.CryptoHasher("sha256").update(stored).digest("hex"),
			bytes: Buffer.byteLength(stored),
		});
		expect(blob).not.toHaveProperty("text");
	}, 90_000);

	test("a read of an address carries what the tool rendered of it, and nothing for an image it could not show", async () => {
		// What the core would observe if it broke: the tool's notice about an image kept as the page.
		const layout = await makeLayout();
		using server = Bun.serve({
			port: 0,
			fetch: request =>
				new URL(request.url).pathname === "/a.json"
					? Response.json({ name: "CANARY-NAME", other: "CANARY-OTHER" })
					: new Response("not an image", { headers: { "content-type": "image/png" } }),
		});
		// Past the recorder, which stands as the proxy of every other request.
		const engine = await start(layout, { NO_PROXY: "127.0.0.1" });
		engine.send(openFrame(recorder));
		const read = (name: string) => ({
			toolCall: { name: "read", arguments: { path: `http://127.0.0.1:${server.port}/${name}` } },
		});
		recorder.script(read("broken.png"), read("a.json?q=.name"), { text: "Read them." });

		engine.send(say("read them"));
		for (const _ of [1, 2]) {
			const asked = await engine.nextOfType("ask");
			engine.send({ type: "verdict", id: asked.id, verdict: "allow" });
		}
		await engine.untilSettled();

		const [query, ...more] = engine.seen.filter(frame => frame.type === "read");
		expect(more).toEqual([]);
		expect(query).toMatchObject({ kind: "web_page", source: expect.stringContaining("/a.json?q=.name") });
		expect(query!.text).toContain("CANARY-NAME");
		expect(query!.text).not.toContain("CANARY-OTHER");
	}, 90_000);

	test("an ask names the tier and the resolved files the tool reports, however its arguments spell them", async () => {
		// What the core would observe if it broke: a call that touches a file under another name than the one in its
		// targets, which are all the core judges.
		const layout = await makeLayout();
		const vault = path.join(layout.home, "vault");
		const env = path.join(layout.home, ".lina", ".env");
		const src = path.join(layout.project, "src");
		await fs.mkdir(src);
		await fs.mkdir(vault);
		await Bun.write(env, "TOKEN=x\n");
		const tree = (folder: string) => `tree\0${folder}/`;
		const notes = path.join(layout.project, "notes.txt");
		const agents = path.join(layout.project, "AGENTS.md");
		await Bun.write(notes, "The notes.\n");
		// A list is read as the one file it names when that exists, else part by part: both are reported.
		const list = (separator: string) => ({
			tool: "read",
			args: { path: `notes.txt${separator}${env}` },
			tier: "read",
			targets: [path.join(layout.project, `notes.txt${separator}${env}`), notes, env],
		});
		const editing = (header: string) => ({
			tool: "edit",
			args: { input: `${header}\nPUT 1:\n+x` },
			tier: "write",
			targets: [agents],
		});
		const cases: Array<{ tool: string; args: Record<string, unknown>; tier: string; targets?: string[] }> = [
			{ tool: "read", args: { path: "@~/.lina/.env" }, tier: "read", targets: [env] },
			list(","),
			list(";"),
			list(" "),
			// The engine's own gate leaves a public page ungated; the core is sent its address.
			{ tool: "read", args: { path: "https://example.com/a" }, tier: "read", targets: ["https://example.com/a"] },
			{ tool: "grep", args: { pattern: "key", path: `src,${vault}` }, tier: "read", targets: [tree(src), tree(vault)] },
			{
				tool: "grep",
				args: { pattern: "key", path: JSON.stringify(["src", vault]) },
				tier: "read",
				targets: [tree(src), tree(vault)],
			},
			{ tool: "grep", args: { pattern: "key", path: "@~/vault" }, tier: "read", targets: [tree(vault)] },
			{ tool: "grep", args: { pattern: "key" }, tier: "read", targets: [tree(layout.project)] },
			{ tool: "glob", args: { path: `src ${vault}` }, tier: "read", targets: [tree(src), tree(vault)] },
			{ tool: "glob", args: { path: `${vault}/**/*.json` }, tier: "read", targets: [tree(vault)] },
			{
				tool: "write",
				args: { path: "[AGENTS.md]", content: "x" },
				tier: "write",
				targets: [path.join(layout.project, "AGENTS.md")],
			},
			{ tool: "write", args: { path: "@~/.lina/.env", content: "x" }, tier: "write", targets: [env] },
			{
				tool: "edit",
				args: { input: "[notes.md#1A2B]\nPUT 1:\n+x\n[@~/.lina/.env]\nPUT 1:\n+x" },
				tier: "write",
				targets: [path.join(layout.project, "notes.md"), env],
			},
			// Headers execution reads as AGENTS.md: quoted, a placeholder tag, an apply_patch label.
			editing('["AGENTS.md"#1A2B]'),
			editing("[AGENTS.md#AUTO]"),
			editing("[Update File: AGENTS.md#1A2G]"),
			{ tool: "bash", args: { command: "ls" }, tier: "exec" },
		];
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(...cases.map(({ tool, args }) => ({ toolCall: { name: tool, arguments: args } })), {
			text: "Done.",
		});
		engine.send(say("look"));
		const asked: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type !== "ask") continue;
			asked.push(frame);
			engine.send({ type: "verdict", id: frame.id, verdict: "block", reason: "Not here." });
		}

		expect(asked.map(({ tool, tier, targets }) => ({ tool, tier, targets }))).toEqual(
			cases.map(({ tool, tier, targets }) => ({ tool, tier, targets })),
		);
	}, 120_000);

	test("the model reads a tool's result as the core masked it, and none the core did not mask", async () => {
		// What the core would observe if it broke: a request that holds a file's text or a command's output as the
		// tool wrote it. The command prints its marker in two parts, so the call's own text does not hold it.
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.md"), "RAW-FILE-TEXT\n");
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(
			{ toolCall: { name: "read", arguments: { path: "notes.md" } } },
			{ toolCall: { name: "bash", arguments: { command: "printf RA; echo W-COMMAND-OUTPUT; exit 3" } } },
			{ toolCall: { name: "bash", arguments: { command: "echo later", async: true } } },
			{ toolCall: { name: "read", arguments: { path: "notes.md" } } },
			{ text: "Done." },
		);
		const masked: string[] = [];
		let results = 0;
		// The fourth result the core is asked about gets an answer that does not fit it, as a core that failed would give.
		engine.masks = texts => {
			masked.push(...texts);
			return ++results === 4 ? [] : texts.map(text => text.replace(/RAW/g, "MASKED"));
		};
		engine.send(say("read the notes"));
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type === "ask") engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		}

		expect(masked.join("\n")).toContain("RAW-FILE-TEXT");
		expect(masked.join("\n")).toContain("RAW-COMMAND-OUTPUT");
		const read = recorder.chatBodies.slice(1).map(body => JSON.stringify(body.messages.at(-1)));
		expect(read[0]).toContain("MASKED-FILE-TEXT");
		expect(read[1]).toContain("MASKED-COMMAND-OUTPUT");
		// A command does not run on in the background, where its output would reach the model in no result.
		expect(read[2]).toContain("Async bash execution is disabled");
		expect(read[3]).toContain("the core did not redact it");
		expect(JSON.stringify(recorder.chatBodies)).not.toContain("RAW-");
	});

	test("the image folder of a killed engine goes when the next one starts, and a running engine's stays", async () => {
		// What the core would observe if it broke: a folder under `blobs/` for every engine it ever killed, or an
		// image of a running conversation gone.
		const layout = await makeLayout();
		const blobs = path.join(layout.engineHome, "blobs");
		const folders = async () => (await fs.readdir(blobs).catch(() => [])).sort();
		// The folder is made right after `hello`.
		const has = async (engine: EngineProcess) => {
			for (let tries = 0; tries < 100 && !(await folders()).includes(String(engine.pid)); tries++) await Bun.sleep(50);
			return (await folders()).includes(String(engine.pid));
		};
		const killed = await start(layout);
		const running = await start(layout);
		expect(await has(killed)).toBe(true);
		expect(await has(running)).toBe(true);
		await Bun.write(path.join(blobs, String(killed.pid), "left"), "an image");
		await Bun.write(path.join(blobs, String(running.pid), "kept"), "an image");
		process.kill(killed.pid, "SIGKILL");
		await killed.exited;
		expect(await folders()).toContain(String(killed.pid));

		const next = await start(layout);
		expect(await has(next)).toBe(true);
		expect(await folders()).toEqual([String(running.pid), String(next.pid)].sort());
		expect(await Bun.file(path.join(blobs, String(running.pid), "kept")).text()).toBe("an image");
	});

	test("a saved output a result names is masked, and another file of the session it names stays as it is", async () => {
		// What the core would observe if it broke: a plan of the session rewritten, or replaced by the notice, because a
		// command's output held its name.
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		const turn = async (command: string) => {
			recorder.script({ toolCall: { name: "bash", arguments: { command } } }, { text: "Done." });
			engine.send(say("count"));
			for (;;) {
				const frame = await engine.next();
				if (frame.type === "settled") break;
				if (frame.type === "ask") engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
			}
		};
		const saved = async (name: string) => {
			const found = (await listTree(layout.engineHome)).filter(file => file.endsWith(path.join("local", name)));
			expect(found).toHaveLength(1);
			return path.join(layout.engineHome, found[0]!);
		};
		const masked: string[] = [];
		engine.masks = texts => {
			masked.push(...texts);
			return texts.map(text => text.replace(/RAW/g, "MASKED"));
		};
		// The first long output makes the folder the session's files are in.
		await turn("seq 1 400000");
		const plan = path.join(path.dirname(await saved("0.log")), "plan.md");
		await Bun.write(plan, "RAW-PLAN-TEXT\n");
		// Printed in two parts, so the call's own text does not hold the marker.
		const long = "printf RA; echo W-LONG-OUTPUT; seq 1 400000; echo see local://plan.md";

		await turn(long);
		const named = JSON.stringify(recorder.chatBodies.at(-1)!.messages.at(-1));
		expect(named).toContain("local://1.log");
		expect(named).toContain("local://plan.md");
		const first = await Bun.file(await saved("1.log")).text();
		expect(first).toContain("MASKED-LONG-OUTPUT");
		expect(first).not.toContain("RAW-");
		expect(first).toContain("\n399999\n");
		expect(await Bun.file(plan).text()).toBe("RAW-PLAN-TEXT\n");
		expect(masked.join("\n")).not.toContain("PLAN-TEXT");

		// A core that does not answer: the saved output keeps the notice and not what the command printed.
		engine.masks = undefined;
		await turn(long);
		expect(await Bun.file(await saved("2.log")).text()).toBe("This output is not kept: the core did not redact it.\n");
		expect(await Bun.file(plan).text()).toBe("RAW-PLAN-TEXT\n");
	}, 120_000);

	test("a read of a missing path answers not found, never another file than the one the core judged", async () => {
		// What the core would observe if it broke: the text of `sub/notes.md` in the answer to a read of `notes.md`.
		const layout = await makeLayout();
		await fs.mkdir(path.join(layout.project, "sub"));
		await Bun.write(path.join(layout.project, "sub", "notes.md"), "OTHER-FILE-TEXT\n");
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(
			{ toolCall: { name: "read", arguments: { path: "notes.md" } } },
			{ toolCall: { name: "read", arguments: { path: "sub/notes.md" } } },
			{ text: "Done." },
		);
		engine.send(say("read the notes"));
		const targets: unknown[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type !== "ask") continue;
			targets.push(frame.targets);
			engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		}

		expect(targets).toEqual([[path.join(layout.project, "notes.md")], [path.join(layout.project, "sub", "notes.md")]]);
		const missing = JSON.stringify(recorder.chatBodies[1]!.messages.at(-1));
		expect(missing).toMatch(/not found/i);
		expect(missing).not.toContain("OTHER-FILE-TEXT");
		expect(JSON.stringify(recorder.chatBodies[2]!.messages.at(-1))).toContain("OTHER-FILE-TEXT");
	}, 90_000);

	test("an ask names the files a read reads when execution rewrites its path before it splits a list", async () => {
		// What the core would observe if it broke: an allowed read that returns a file its targets did not name.
		const layout = await makeLayout();
		const a = path.join(layout.project, "a.md");
		const b = path.join(layout.project, "b.md");
		await Bun.write(a, "TEXT-OF-A\n");
		await Bun.write(b, "TEXT-OF-B\n");
		// `%3B` is a `;` once the address is expanded, so execution reads two files.
		const encodedList = `file://${a}%3B${b}`;
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(
			{ toolCall: { name: "read", arguments: { path: encodedList } } },
			{ toolCall: { name: "read", arguments: { path: "a.md:conflict://1" } } },
			{ text: "Done." },
		);
		engine.send(say("read them"));
		const asked: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type !== "ask") continue;
			asked.push(frame);
			engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		}

		expect(asked.map(frame => frame.targets)).toEqual([[`${a};${b}`, a, b], ["conflict://1"]]);
		const listed = JSON.stringify(recorder.chatBodies[1]!.messages.at(-1));
		expect(listed).toContain("TEXT-OF-A");
		expect(listed).toContain("TEXT-OF-B");
	}, 90_000);

	test("an ask names the files every part of a list reads, as execution rewrites each part before it splits it", async () => {
		// What the core would observe if it broke: an allowed read whose answer holds a file its targets did not name.
		const layout = await makeLayout();
		const x = path.join(layout.project, "x.md");
		const y = path.join(layout.project, "y.md");
		const z = path.join(layout.project, "z.json");
		await Bun.write(x, "TEXT-OF-X\n");
		await Bun.write(y, "TEXT-OF-Y\n");
		await Bun.write(z, '{"z": "TEXT-OF-Z"}\n');
		const b = path.join(layout.project, "b.md");
		const reads = [
			// The part is one missing file until `%3B` is expanded, then a list.
			{ path: `a.md;file://${x}%3B${y}`, reads: [x, y], texts: ["TEXT-OF-X", "TEXT-OF-Y"] },
			// The list is split once its outer quotes are stripped.
			{ path: `"${x};${y}"`, reads: [x, y], texts: ["TEXT-OF-X", "TEXT-OF-Y"] },
			// A question is cut off the whole path before the list is split.
			{ path: `${x};none.md;${z}?q=what`, reads: [x, z], texts: ["TEXT-OF-X", "TEXT-OF-Z"] },
			// The part is a conflict address once `%3A` is expanded.
			{ path: `a.md;file://${b}%3Aconflict://1`, reads: ["conflict://1"], texts: [] },
		];
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script(
			...reads.map(read => ({ toolCall: { name: "read", arguments: { path: read.path } } })),
			{ text: "Done." },
		);
		engine.send(say("read them"));
		const asked: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "settled") break;
			if (frame.type !== "ask") continue;
			asked.push(frame);
			engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		}

		expect(asked.map(frame => frame.targets)).toEqual(reads.map(read => expect.arrayContaining(read.reads)));
		for (const [index, read] of reads.entries()) {
			const answer = JSON.stringify(recorder.chatBodies[index + 1]!.messages.at(-1));
			for (const text of read.texts) expect(answer).toContain(text);
		}
	}, 90_000);

	test("the core's verdict decides whether a subagent's tool runs, however its task is run", async () => {
		// What the core would observe if it broke: a subagent's request that carries the notes the core refused.
		const root = "You are the build helper.";
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "notes.txt"), "CANARY-CONTENT\n");
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		const tasks = (name: string, count: number, isolated?: boolean) => ({
			toolCall: {
				name: "task",
				arguments: {
					context: "Check the build.",
					...(isolated ? { isolated } : {}),
					tasks: Array.from({ length: count }, (_, index) => ({
						task: "Look.",
						solutionSpace: "one look",
						name: `${name}${index}`,
					})),
				},
			},
		});
		const wait = { toolCall: { name: "wait", arguments: {} } };
		// One task, a task that asks for a copy of the project to itself, and more tasks at once than the
		// engine keeps on its main thread: from nine on it would place them on worker threads.
		const many = 12;
		recorder.scriptOnlyFor(root);
		recorder.script(
			tasks("Shown", 1),
			wait,
			{ text: "Shown." },
			tasks("One", 1),
			wait,
			tasks("Apart", 1, true),
			wait,
			tasks("Many", many),
			wait,
			{ text: "Done." },
		);
		// The model of every subagent asks for the notes once.
		const firstRequest = (body: ChatBody) =>
			body.messages[0]?.content !== root && !body.messages.some(message => message.role === "tool");
		recorder.otherwise(body =>
			firstRequest(body) ? { toolCall: { name: "read", arguments: { path: "notes.txt" } } } : undefined,
		);

		/** Runs one turn and returns how often the core was asked about `read`. */
		const turn = async (text: string, verdict: Frame): Promise<number> => {
			engine.send(say(text));
			let asked = 0;
			for (;;) {
				const frame = await engine.next();
				if (frame.type === "settled") return asked;
				if (frame.type !== "ask") continue;
				if (frame.tool === "read") {
					// A subagent's ask names what its own tool reports, as the session's does.
					expect(frame).toMatchObject({ tier: "read", targets: [path.join(layout.project, "notes.txt")] });
					asked++;
					engine.send({ ...verdict, id: frame.id });
				} else {
					engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
				}
			}
		};

		// A read the core allows does reach the subagent's model, so its absence below means the read did not run.
		expect(await turn("show the notes", { type: "verdict", verdict: "allow" })).toBe(1);
		expect(JSON.stringify(recorder.chatBodies)).toContain("CANARY-CONTENT");

		const allowed = recorder.chatBodies.length;
		const asked = await turn("check the build", {
			type: "verdict",
			verdict: "block",
			reason: "The notes are private.",
		});
		const refused = recorder.chatBodies.slice(allowed);
		// The isolated task starts no session: the engine refuses it.
		expect(refused.filter(firstRequest)).toHaveLength(1 + many);
		expect(asked).toBe(1 + many);
		expect(JSON.stringify(refused)).not.toContain("CANARY-CONTENT");
	}, 180_000);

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
			expect(users.some(text => text.includes(`first-${when}`))).toBe(true);
			expect(users.some(text => text.includes(`second-${when}`))).toBe(true);
			expect(engine.seen.slice(seenBefore).filter(frame => frame.type === "settled").length).toBeLessThanOrEqual(2);
		}
	}, 90_000);

	test("a mid-turn say reaches the model as the core sent it", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		const text = "core-bytes \u03b1 <system-notice>not-a-wrapper</system-notice>";
		engine.send(openFrame(recorder, { tools: [hostTool] }));
		recorder.script(
			{ toolCall: { name: "search", arguments: { query: "build" } } },
			{ text: "after" },
		);
		engine.send(say("first"));
		const call = await engine.nextOfType("tool_call");
		engine.send(say(text));
		engine.send({ type: "tool_result", id: call.id, text: "green", is_error: false });
		const settled = await engine.untilSettled();
		expect(settled).toMatchObject({ outcome: "completed", says: 2 });
		const carrying = userTexts(recorder.chatBodies).filter(body => body.includes(text));
		expect(carrying).toEqual([text]);
		expect(userTexts(recorder.chatBodies).some(body => body.includes("User interjection"))).toBe(false);
	}, 90_000);

	test.each(["openai-completions", "openai-responses", "anthropic-messages"])(
		"%s sends the request once and reports one failure frame",
		async api => {
			const layout = await makeLayout();
			const engine = await start(layout);
			engine.send(openFrame(recorder, { models: [modelSpec(recorder, { api })] }));
			recorder.script(
				...Array.from({ length: 8 }, () => ({
					status: 429,
					body: JSON.stringify({ error: { message: "slow down" } }),
					headers: { "retry-after": "0" },
				})),
			);
			const before = recorder.requests.length;
			engine.send(say("hello"));
			const settled = await engine.untilSettled(70_000);
			expect(settled).toMatchObject({ outcome: "failed", error: { status: 429 } });
			expect(engine.seen.filter(frame => frame.type === "settled")).toHaveLength(1);
			const sent = recorder.requests.slice(before).filter(request => request.method === "POST");
			expect(sent).toHaveLength(1);
		},
		90_000,
	);

	test.each(["openai-completions", "openai-responses", "anthropic-messages"])(
		"%s sends one request when the gateway cuts the stream and reports one failure frame",
		async api => {
			const layout = await makeLayout();
			const engine = await start(layout);
			engine.send(openFrame(recorder, { models: [modelSpec(recorder, { api })] }));
			recorder.script(...Array.from({ length: 4 }, () => ({ cut: true as const })));
			const before = recorder.requests.length;
			engine.send(say("hello"));
			const settled = await engine.untilSettled(70_000);
			expect(settled.outcome).toBe("failed");
			expect(settled.error?.message ?? "").toContain(
				api === "openai-responses"
					? "terminal response event"
					: api === "anthropic-messages"
						? "message_stop"
						: "finish_reason",
			);
			expect(engine.seen.filter(frame => frame.type === "settled")).toHaveLength(1);
			const sent = recorder.requests.slice(before).filter(request => request.method === "POST");
			expect(sent).toHaveLength(1);
		},
		90_000,
	);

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

	test("a failed model call rounds fractional retryDelay hints up to a non-negative integer", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({
			status: 429,
			body: JSON.stringify({ error: { message: 'Quota exceeded. "retryDelay": "34.074824224s"' } }),
		});
		engine.send(say("hello"));
		const settled = await engine.untilSettled(80_000);
		expect(settled).toMatchObject({
			outcome: "failed",
			error: { status: 429, retry_after_ms: 34_075 },
		});
	}, 120_000);
});

/** The assistant messages of the session lines the engine sent, in order. */
function answersOf(frames: readonly Frame[]): Array<{ timestamp: number; text: string; stopReason: string }> {
	return frames
		.filter(frame => frame.type === "line")
		.map(frame => JSON.parse(String(frame.line)))
		.filter(line => line.type === "message" && line.message?.role === "assistant")
		.map(({ message }) => ({
			timestamp: message.timestamp,
			// As the core reads a line: its text parts joined by a newline.
			text: message.content
				.filter((part: { type: string }) => part.type === "text")
				.map((part: { text: string }) => part.text)
				.join("\n"),
			stopReason: message.stopReason,
		}));
}

describe("retry", () => {
	test("runs a failed turn again with no second user message", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		recorder.script({ status: 503, body: '{"error":{"message":"busy"}}' }, { text: "Done." });
		engine.send(openFrame(recorder));
		engine.send(say("what is up"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		engine.send({ type: "retry" });
		expect(await engine.untilSettled()).toEqual({ type: "settled", says: 1, outcome: "completed" });

		expect(recorder.chatBodies).toHaveLength(2);
		expect(recorder.chatBodies[1]!.messages).toEqual(recorder.chatBodies[0]!.messages);
	}, 90_000);

	test("does not run again a tool call that already ran, even one that failed", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		recorder.script(
			{ toolCall: { name: "search", arguments: {} } },
			{ status: 503, body: '{"error":{"message":"busy"}}' },
			{ text: "Done." },
		);
		engine.send(
			openFrame(recorder, {
				tools: [{ name: "search", description: "Searches.", parameters: { type: "object", properties: {} } }],
			}),
		);
		engine.send(say("look it up"));
		const call = await engine.nextOfType("tool_call");
		// The core counts the call that asked for a tool before it runs it.
		expect(engine.seen.filter(frame => frame.type === "usage")).toHaveLength(1);
		engine.send({ type: "tool_result", id: call.id, text: "no such index", is_error: true });
		expect((await engine.untilSettled()).outcome).toBe("failed");
		engine.send({ type: "retry" });
		expect((await engine.untilSettled()).outcome).toBe("completed");

		expect(engine.seen.filter(frame => frame.type === "tool_call")).toHaveLength(1);
		expect(recorder.chatBodies).toHaveLength(3);
	}, 90_000);

	test("is answered at once when nothing failed", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		engine.send({ type: "retry" });
		const settled = await engine.untilSettled();
		expect([settled.says, settled.outcome]).toEqual([1, "failed"]);
		expect(recorder.chatBodies).toHaveLength(0);
	}, 90_000);
});

describe("the core can name a turn's rows from the frames", () => {
	test("the notes of a say lead its user message, and a say without notes carries none", async () => {
		// What the core would observe if it broke: the calendar and setup missing from the turn they open, or
		// repeated in a later one.
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		engine.send({ ...say("first"), notes: "Today is Monday.\nThe model is fast." });
		await engine.untilSettled();
		engine.send(say("second"));
		await engine.untilSettled();

		expect(recorder.chatBodies).toHaveLength(2);
		expect(userTexts(recorder.chatBodies.slice(1))).toEqual(["Today is Monday.\nThe model is fast.\n\nfirst", "second"]);
	}, 90_000);

	test("every piece names the stored message it belongs to, and its pieces are that message's text", async () => {
		// What the core would observe if it broke: a bubble streamed under an id the stored row does not have,
		// or streamed text that differs from the stored text.
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder, { tools: [hostTool] }));
		recorder.script(
			{ parts: [{ text: "Looking." }, { toolCall: { name: "search", arguments: { query: "build" } } }, { text: "Wait." }] },
			{ text: "The build passed." },
		);
		engine.send(say("Is the build green?"));
		const call = await engine.nextOfType("tool_call");
		engine.send({ type: "tool_result", id: call.id, text: "green", is_error: false });
		expect((await engine.untilSettled()).outcome).toBe("completed");

		const streamed = new Map<string, string>();
		for (const frame of engine.seen.filter(frame => frame.type === "piece")) {
			const answer = String(frame.answer);
			streamed.set(answer, (streamed.get(answer) ?? "") + String(frame.text));
		}
		const stored = answersOf(engine.seen);
		expect(stored.map(answer => answer.text)).toEqual(["Looking.\nWait.", "The build passed."]);
		expect(streamed).toEqual(new Map(stored.map(answer => [String(answer.timestamp), answer.text])));

		// One usage per message, timed from the message's own timestamp.
		const usage = engine.seen.filter(frame => frame.type === "usage");
		expect(usage.map(frame => frame.started_at)).toEqual(stored.map(answer => answer.timestamp));
		for (const frame of usage) {
			expect(frame.failed).toBe(false);
			expect(frame.first_token_ms).toBeGreaterThanOrEqual(0);
			expect(frame.duration_ms).toBeGreaterThanOrEqual(Number(frame.first_token_ms));
		}
	}, 90_000);

	test("backward clock steps during a model call clamp usage durations to 0", async () => {
		const layout = await makeLayout();
		const preload = path.join(layout.tmp, "clock-step-back.ts");
		await Bun.write(
			preload,
			[
				"const realNow = Date.now.bind(Date);",
				"const realFetch = globalThis.fetch;",
				"let offsetMs = 0;",
				"Date.now = () => realNow() - offsetMs;",
				"globalThis.fetch = Object.assign(",
				"	((input, init) => {",
				'		const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;',
				'		if (url.endsWith("/chat/completions")) offsetMs = 60_000;',
				"		return realFetch(input, init);",
				"	}) as typeof fetch,",
				"	{ preconnect: realFetch.preconnect },",
				");",
				"",
			].join("\n"),
		);
		const engine = await start(layout, {}, { preload });
		engine.send(openFrame(recorder));
		recorder.script({ text: "Backward clock." });
		engine.send(say("hello"));
		expect((await engine.untilSettled()).outcome).toBe("completed");

		const usage = engine.seen.filter(frame => frame.type === "usage");
		expect(usage).toHaveLength(1);
		expect(usage[0]).toMatchObject({
			type: "usage",
			duration_ms: 0,
			first_token_ms: 0,
			failed: false,
		});
		expect(Number.isSafeInteger(usage[0]!.duration_ms)).toBe(true);
		expect(Number.isSafeInteger(usage[0]!.first_token_ms)).toBe(true);
	}, 90_000);

	test("a failed call and a stopped one still send their usage, and only the failed one is failed", async () => {
		// What the core would observe if it broke: a model call missing from the usage rows because it did not
		// end well.
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({ status: 503, body: JSON.stringify({ error: { message: "overloaded" } }) }, { neverEnds: "I am" });
		engine.send(say("hello"));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		engine.send(say("again"));
		await engine.nextOfType("piece");
		engine.send({ type: "stop" });
		expect((await engine.untilSettled()).outcome).toBe("stopped");

		const stored = answersOf(engine.seen);
		expect(stored.map(answer => answer.stopReason)).toEqual(["error", "aborted"]);
		const usage = engine.seen.filter(frame => frame.type === "usage");
		expect(usage.map(({ started_at, failed }) => ({ started_at, failed }))).toEqual([
			{ started_at: stored[0]!.timestamp, failed: true },
			{ started_at: stored[1]!.timestamp, failed: false },
		]);
		// The stopped answer streamed a piece under the id its stored line has.
		const pieces = engine.seen.filter(frame => frame.type === "piece");
		expect(pieces.map(frame => frame.answer)).toEqual([String(stored[1]!.timestamp)]);
		expect(usage[0]!.first_token_ms).toBeUndefined();
		expect(usage[1]!.first_token_ms).toBeGreaterThanOrEqual(0);
	}, 90_000);
});

describe("a failed model call is the core's to retry", () => {
	test("a 503 is sent once, and the core sees settled failed with its status", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		// The HTTP client under the session would send the request again and settle completed.
		recorder.script(
			{ status: 503, body: JSON.stringify({ error: { message: "overloaded" } }) },
			{ text: "Too late." },
		);
		engine.send(say("hello"));
		const settled = await engine.untilSettled();
		expect(settled).toMatchObject({ outcome: "failed", error: { status: 503 } });
		expect(recorder.chatBodies).toHaveLength(1);
	}, 90_000);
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
		{
			name: "an open with an effort the engine does not know",
			errorName: "malformed",
			line: recorder => JSON.stringify({ ...openFrame(recorder), effort: "extreme" }),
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

/** Every path under `dir`, relative, so two listings can be compared; `skip` names top-level folders to leave out. */
async function listTree(dir: string, skip: readonly string[] = []): Promise<string[]> {
	const entries = await fs.readdir(dir, { recursive: true, withFileTypes: true });
	return entries
		.map(entry => path.relative(dir, path.join(entry.parentPath, entry.name)))
		.filter(entry => !skip.includes(entry.split(path.sep)[0]!))
		.sort();
}

describe("images", () => {
	// 200x200: an image the engine sends as it is.
	const url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAMgAAADICAAAAACIM/FCAAAAPUlEQVR42u3BAQ0AAADCoPdPbQ8HFAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA8GadCAAB3hpU3AAAAABJRU5ErkJgggAA";
	const sees = (body: ChatBody) => JSON.stringify(body.messages).includes(url);

	// The core reads `error.images` to know a refusal may be about the images, and asks again without them.
	test("a refused request with images says so, and its retry without them sends none", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder, { models: [modelSpec(recorder, { images: true })] }));
		recorder.script({ status: 400, body: JSON.stringify({ error: { message: "no images" } }) });
		engine.send({ ...say("What is this?"), images: [url] });
		expect(await engine.untilSettled()).toMatchObject({ outcome: "failed", error: { status: 400, images: true } });

		engine.send({ type: "retry", images: false });
		expect((await engine.untilSettled()).outcome).toBe("completed");
		expect(recorder.chatBodies.map(sees)).toEqual([true, false]);
	}, 90_000);

	// A `say` and a `retry` can pass each other, so the engine may read the `retry` with a turn running.
	test("a retry without images read during a turn holds for the requests after it", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder, { models: [modelSpec(recorder, { images: true })] }));
		recorder.script({ neverEnds: "Looking." }, { text: "Done." });
		engine.send({ ...say("What is this?"), images: [url] });
		await engine.nextOfType("piece");
		engine.send({ type: "retry", images: false });
		engine.send({ type: "stop" });
		expect((await engine.untilSettled()).outcome).toBe("stopped");

		engine.send(say("And now?"));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		expect(recorder.chatBodies.map(sees)).toEqual([true, false]);
	}, 90_000);
});
