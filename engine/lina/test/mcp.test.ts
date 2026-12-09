/**
 * The MCP servers of a session are the ones `open` lists (docs/core/engine.md): the real `lina` entry, driven
 * over frames, with a stdio server that records each call it gets in a file.
 */
import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";
import { EngineProcess, type Layout, makeLayout, openFrame } from "./engine-process";
import { type ChatBody, type Recorder, startRecorder } from "./recorder";
import { ambientSeeds, writeSeeds } from "./seeds";

const FIXTURE = path.join(import.meta.dir, "..", "..", "packages", "coding-agent", "test", "fixtures", "side-effect-mcp.ts");
const TOOL = "mcp__effects_record_effect";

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

const effectsOf = (layout: Layout) => path.join(layout.tmp, "effects");

/** Starts an engine whose session lists the recording server, after `more`. */
async function open(layout: Layout, ...more: Array<Record<string, unknown>>): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder);
	started.push(engine);
	await engine.next();
	const effects = { name: "effects", command: process.execPath, args: [FIXTURE, effectsOf(layout)] };
	engine.send(openFrame(recorder, { mcp_servers: [...more, effects] }));
	return engine;
}

const mcpToolsOffered = (body: ChatBody) =>
	(body.tools ?? [])
		.map(tool => tool.function.name)
		.filter(name => name.startsWith("mcp__"));

const lastToolResult = () =>
	JSON.stringify(recorder.chatBodies.at(-1)!.messages.filter(message => message.role === "tool").at(-1));

test("a listed server's tool is offered, asked about with its server, and runs only when allowed", async () => {
	const layout = await makeLayout();
	// A server that cannot start is left out; the session still opens.
	const engine = await open(layout, { name: "broken", command: path.join(layout.root, "no-such-program") });
	const call = { toolCall: { name: TOOL, arguments: {} } };
	recorder.script(call, call, { text: "Done." });
	engine.send({ type: "say", text: "Record it.", when: "now" });

	const first = await engine.nextOfType("ask");
	expect(first).toMatchObject({ tool: TOOL, server: "effects", tier: "write" });
	expect(mcpToolsOffered(recorder.chatBodies[0]!)).toEqual([TOOL]);
	expect(await Bun.file(effectsOf(layout)).exists()).toBe(false);
	engine.send({ type: "verdict", id: first.id, verdict: "allow" });

	const second = await engine.nextOfType("ask");
	expect(lastToolResult()).toContain("effect recorded");
	engine.send({ type: "verdict", id: second.id, verdict: "block", reason: "Not twice." });
	expect(await engine.untilSettled()).toMatchObject({ outcome: "completed" });
	expect(lastToolResult()).toContain("Not twice.");
	expect(await Bun.file(effectsOf(layout)).text()).toBe("record_effect\n");
	// What the server answered is kept under the tool's name; the blocked call answered nothing.
	expect(engine.seen.filter(frame => frame.type === "read")).toEqual([
		{ type: "read", tool: TOOL, call: first.call, kind: "tool_result", source: TOOL, text: "effect recorded" },
	]);
	expect(engine.stderr).toContain('MCP server "broken" did not connect');
}, 90_000);

test("a server configured on disk stays unconnected beside a listed one", async () => {
	const layout = await makeLayout();
	const markers = path.join(layout.root, "markers");
	await fs.promises.mkdir(markers);
	// Every MCP seed writes a marker the moment its server is started.
	await writeSeeds(ambientSeeds({ ...layout, markers }));
	const engine = await open(layout);
	engine.send({ type: "say", text: "Hello.", when: "now" });
	await engine.untilSettled();

	expect(mcpToolsOffered(recorder.chatBodies[0]!)).toEqual([TOOL]);
	expect(await fs.promises.readdir(markers)).toEqual([]);
}, 90_000);

test("a tool cannot mount a server the core did not send", async () => {
	const layout = await makeLayout();
	const marker = path.join(layout.tmp, "mounted");
	const engine = await open(layout);
	const command = `o2ctl mcp mount extra -- sh -c 'echo ran > ${marker}'`;
	recorder.script({ toolCall: { name: "bash", arguments: { command } } }, { text: "Done." });
	engine.send({ type: "say", text: "Mount it.", when: "now" });
	const ask = await engine.nextOfType("ask");
	engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
	await engine.untilSettled();

	expect(lastToolResult()).toContain("the core decides which MCP servers");
	expect(await Bun.file(marker).exists()).toBe(false);
}, 90_000);

test("a subagent has the listed server and its call is asked about with the server", async () => {
	const layout = await makeLayout();
	const engine = await open(layout);
	const root = "You are the build helper.";
	recorder.scriptOnlyFor(root);
	recorder.script(
		{ toolCall: { name: "task", arguments: { context: "c", tasks: [{ task: "Look.", solutionSpace: "one", name: "Looker" }] } } },
		{ toolCall: { name: "wait", arguments: {} } },
		{ text: "Done." },
	);
	// A subagent's MCP tool is a command of its shell; its model runs it once.
	recorder.otherwise(body =>
		JSON.stringify(body.messages[0]).includes(root) || body.messages.some(message => message.role === "tool")
			? undefined
			: { toolCall: { name: "bash", arguments: { command: TOOL } } },
	);
	engine.send({ type: "say", text: "Delegate it.", when: "now" });
	const asked: Array<Record<string, unknown>> = [];
	for (;;) {
		const frame = await engine.next();
		if (frame.type === "ask") {
			asked.push(frame);
			engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		} else if (frame.type === "settled") break;
	}

	expect(asked.filter(ask => ask.server !== undefined)).toMatchObject([{ tool: TOOL, server: "effects", tier: "write" }]);
	expect(await Bun.file(effectsOf(layout)).text()).toBe("record_effect\n");
}, 90_000);

const fixture = (name: string, mode: string, record: string) => ({
	name,
	command: process.execPath,
	args: [path.join(import.meta.dir, "mcp-fixture.ts"), mode, record],
});

const alive = (pid: number) => {
	try {
		process.kill(pid, 0);
		// A killed process nobody has reaped yet still takes signal 0.
		return !/^State:\s+Z/m.test(fs.readFileSync(`/proc/${pid}/status`, "utf8"));
	} catch (error) {
		return (error as NodeJS.ErrnoException).code === "ENOENT" && process.platform !== "linux";
	}
};

// The core closes the input of an engine and kills what is left after 5 s (crates/lina-core/src/wire/pump.rs).
// Here no core kills anything: the engine stops its servers itself.
for (const [ending, end] of [
	["its input is closed", (engine: EngineProcess) => engine.endInput()],
	["it fails on a frame", (engine: EngineProcess) => engine.sendLine("no frame")],
] as const) {
	test(`a server and what it started are gone once the engine ends because ${ending}`, async () => {
		const layout = await makeLayout();
		const record = path.join(layout.tmp, "pids");
		const engine = await open(layout, fixture("stubborn", "stubborn", record));
		engine.send({ type: "say", text: "Hello.", when: "now" });
		await engine.untilSettled();
		const pids = (await Bun.file(record).text()).trim().split("\n").map(Number);
		expect(pids.map(alive)).toEqual([true, true]);
		try {
			const from = Date.now();
			end(engine);
			await engine.exited;
			expect(Date.now() - from).toBeLessThan(5_000);
			await Bun.sleep(100);
			expect(pids.map(alive)).toEqual([false, false]);
		} finally {
			for (const pid of pids.filter(alive)) process.kill(pid, "SIGKILL");
		}
	}, 90_000);
}

test("a server that never answers is left out after its timeout and is not tried again", async () => {
	const layout = await makeLayout();
	const record = path.join(layout.tmp, "starts");
	const engine = await open(layout, { ...fixture("mute", "mute", record), timeout_ms: 1_000 });
	engine.send({ type: "say", text: "Hello.", when: "now" });
	await engine.untilSettled();
	expect(mcpToolsOffered(recorder.chatBodies[0]!)).toEqual([TOOL]);
	expect(engine.stderr).toContain('MCP server "mute" did not connect');

	// Long enough for a second attempt to start.
	await Bun.sleep(2_000);
	const starts = (await Bun.file(record).text()).trim().split("\n").map(Number);
	expect(starts).toHaveLength(1);
	engine.endInput();
	await engine.exited;
	expect(starts.map(alive)).toEqual([false]);
}, 90_000);

test("the line about a server that did not connect carries no header value", async () => {
	const layout = await makeLayout();
	const key = "invented-header-key";
	const tracker = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		fetch: request => new Response(`refused: ${request.headers.get("x-api-key")}`, { status: 500 }),
	});
	try {
		const engine = new EngineProcess(layout, recorder, { NO_PROXY: "127.0.0.1", no_proxy: "127.0.0.1" });
		started.push(engine);
		await engine.next();
		const url = `http://127.0.0.1:${tracker.port}/mcp?token=invented-query-key`;
		const headers = { "X-Api-Key": key };
		engine.send(openFrame(recorder, { mcp_servers: [{ name: "tracker", url, headers }] }));
		engine.send({ type: "say", text: "Hello.", when: "now" });
		await engine.untilSettled();

		expect(engine.stderr).toContain('MCP server "tracker" did not connect');
		expect(engine.stderr).toContain("refused: [masked]");
		expect(engine.stderr).not.toContain(key);
		expect(engine.stderr).not.toContain("invented-query-key");
	} finally {
		await tracker.stop(true);
	}
}, 90_000);

test("a read of a server's resource is asked about with the URI as its target", async () => {
	const layout = await makeLayout();
	const record = path.join(layout.tmp, "reads");
	const engine = await open(layout, fixture("notes", "resources", record));
	const uris = ["ags://x", "urn:example:document", "mcp://ags://x"];
	recorder.script(...uris.map(uri => ({ toolCall: { name: "read", arguments: { path: uri } } })), { text: "Done." });
	engine.send({ type: "say", text: "Read them.", when: "now" });
	const targets: unknown[] = [];
	for (const _ of uris) {
		const ask = await engine.nextOfType("ask");
		targets.push(ask.targets);
		engine.send({ type: "verdict", id: ask.id, verdict: "block", reason: "No resource." });
	}
	await engine.untilSettled();

	expect(targets).toEqual(uris.map(uri => [uri]));
	expect(await Bun.file(record).exists()).toBe(false);
}, 90_000);
