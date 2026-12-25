/** Validation tests for `open` frame fields: `mcp_servers`, `tool_limit`, `env`, `subagents`, `agents` and `compaction` (docs/core/engine.md). */
import { expect, test } from "bun:test";
import * as path from "node:path";
import { type OpenFrame, parseCoreFrame } from "../frames";

const open = (extra: Record<string, unknown> = {}) =>
	JSON.stringify({
		type: "open",
		version: 1,
		system_prompt: "",
		tools: [],
		models: [],
		model: "m",
		effort: "none",
		session: "conversation-1",
		mcp_servers: [],
		result_max: 32_000,
		subagents: limits,
		agents: [],
		...extra,
	});
const limits = { depth: 1, at_once: 4, answers: 30, turn_requests: 120 };
const stdio = { name: "notes", command: "notes-mcp", load_mode: "discoverable" };
const http = { name: "tracker", url: "http://127.0.0.1:4100/mcp", load_mode: "essential" };

test("both kinds of server are read with what they carry", () => {
	const servers = [
		{ ...stdio, args: ["--read-only"], env: { DIR: "/srv" }, timeout_ms: 10 },
		{ ...http, headers: { Authorization: "invented-key" } },
	];
	expect((parseCoreFrame(open({ mcp_servers: servers })) as OpenFrame).mcp_servers).toEqual(servers);
});

test.each([
	["an unknown load mode", [{ ...stdio, load_mode: "maybe" }], '"load_mode"'],
	["an invalid tool override", [{ ...http, tool_modes: { find: true } }], '"tool_modes"'],
	["two servers of one name", [stdio, { ...http, name: "notes" }], "two MCP servers"],
	["a command and a url", [{ ...stdio, url: http.url }], "exactly one"],
	["neither a command nor a url", [{ name: "notes" }], "exactly one"],
	["no name", [{ command: "notes-mcp" }], '"name"'],
	["a command that is no string", [{ ...stdio, command: 1 }], '"command"'],
	["a url that is no string", [{ ...http, url: 1 }], '"url"'],
	["args that are no strings", [{ ...stdio, args: [1] }], '"args"'],
	["an env value that is no string", [{ ...stdio, env: { DIR: 1 } }], '"env"'],
	["headers that are a list", [{ ...http, headers: ["a"] }], '"headers"'],
	["a timeout of 0", [{ ...stdio, timeout_ms: 0 }], '"timeout_ms"'],
	["a negative timeout", [{ ...http, timeout_ms: -1 }], '"timeout_ms"'],
	["a timeout that is no number", [{ ...stdio, timeout_ms: "10" }], '"timeout_ms"'],
])("%s is malformed", (_name, mcp_servers, problem) => {
	expect(() => parseCoreFrame(open({ mcp_servers }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining(problem as string) }),
	);
});

test("the example open line of the protocol document is accepted", async () => {
	const doc = await Bun.file(path.join(import.meta.dir, "..", "..", "..", "docs", "core", "engine.md")).text();
	const parsed = parseCoreFrame(doc.split("\n").find(text => text.startsWith('{"type":"open"'))!) as OpenFrame;
	expect(parsed.mcp_servers.map(s => s.name)).toEqual(["notes", "tracker"]);
	expect(parsed.env).toEqual({ DEPLOY_TOKEN: "invented-token" });
	expect(parsed.subagents).toEqual({ depth: 1, at_once: 4, answers: 30, turn_requests: 120 });
	expect(parsed.agents).toEqual([
		{ name: "checker", description: "Checks one claim against the notes.", prompt: "You check one claim." },
	]);
});

test("the subagent limits and the agents are read with what they carry", () => {
	const agents = [{ name: "checker", description: "Checks a claim.", prompt: "You check one claim." }];
	const parsed = parseCoreFrame(
		open({ subagents: { depth: 2, at_once: 1, answers: 2, turn_requests: 3 }, agents }),
	) as OpenFrame;
	expect(parsed.subagents).toEqual({ depth: 2, at_once: 1, answers: 2, turn_requests: 3 });
	expect(parsed.agents).toEqual(agents);
});

test.each([
	["no tool mode", { tools: [{ name: "notes", description: "", parameters: {} }] }, '"load_mode"'],
	[
		"an unknown tool mode",
		{ tools: [{ name: "notes", description: "", parameters: {}, load_mode: "hidden" }] },
		'"load_mode"',
	],
	[
		"a reserved tool name",
		{ tools: [{ name: "tool_search", description: "", parameters: {}, load_mode: "essential" }] },
		"reserved",
	],
	["no limits", { subagents: undefined }, '"subagents"'],
	["a lowercase size", { subagents: { ...limits, models: { s: {} } } }, "size"],
	[
		"an absent model",
		{ subagents: { ...limits, models: { M: { model: "model-a", reasoning_effort: "high" } } } },
		"missing from models",
	],
	["a limit of 0", { subagents: { ...limits, at_once: 0 } }, '"at_once"'],
	["a part of a request", { subagents: { ...limits, answers: 1.5 } }, '"answers"'],
	["a missing limit", { subagents: { depth: 1, at_once: 4, answers: 30 } }, '"turn_requests"'],
	["no depth", { subagents: { at_once: 4, answers: 30, turn_requests: 120 } }, '"depth"'],
	["a depth of 0", { subagents: { ...limits, depth: 0 } }, '"depth"'],
	["a part of a depth", { subagents: { ...limits, depth: 1.5 } }, '"depth"'],
	["no agents", { agents: undefined }, '"agents"'],
	[
		"two agents of one name",
		{
			agents: [
				{ name: "a", description: "", prompt: "" },
				{ name: "a", description: "", prompt: "" },
			],
		},
		"two agents",
	],
	["an agent with no prompt", { agents: [{ name: "a", description: "" }] }, '"prompt"'],
])("%s is malformed", (_name, extra, problem) => {
	expect(() => parseCoreFrame(open(extra))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining(problem as string) }),
	);
});

test("the round limit is read as a whole number above 0, and none is no limit", () => {
	expect((parseCoreFrame(open({ round_limit: 30 })) as OpenFrame).round_limit).toBe(30);
	expect((parseCoreFrame(open()) as OpenFrame).round_limit).toBeUndefined();
});

test.each([
	["0", 0],
	["negative", -1],
	["fractional", 1.5],
	["not a number", "30"],
	["null", null],
])("a round limit that is %s is malformed", (_name, round_limit) => {
	expect(() => parseCoreFrame(open({ round_limit }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"round_limit"') }),
	);
});

test("env is read as names to values, and none is an empty one", () => {
	expect((parseCoreFrame(open({ env: { DEPLOY_TOKEN: "invented-token" } })) as OpenFrame).env).toEqual({
		DEPLOY_TOKEN: "invented-token",
	});
	expect((parseCoreFrame(open()) as OpenFrame).env).toEqual({});
});

test.each([
	["a list", ["DEPLOY_TOKEN"]],
	["a value that is no string", { DEPLOY_TOKEN: 1 }],
])("an env that is %s is malformed", (_name, env) => {
	expect(() => parseCoreFrame(open({ env }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"env"') }),
	);
});

test("the subagents' prompt is read when open carries one, and none is no key", () => {
	expect((parseCoreFrame(open({ subagent_prompt: "You help." })) as OpenFrame).subagent_prompt).toBe("You help.");
	expect(parseCoreFrame(open())).not.toHaveProperty("subagent_prompt");
	expect(() => parseCoreFrame(open({ subagent_prompt: 1 }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"subagent_prompt"') }),
	);
});

test("an open that takes over a turn says so, and one without the key is read as before", () => {
	expect((parseCoreFrame(open({ takes_over: true })) as OpenFrame).takes_over).toBe(true);
	expect(parseCoreFrame(open())).not.toHaveProperty("takes_over");
	expect(() => parseCoreFrame(open({ takes_over: "yes" }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"takes_over"') }),
	);
});

test("compaction is the engine's only when open says so", () => {
	expect((parseCoreFrame(open({ compaction: true })) as OpenFrame).compaction).toBe(true);
	expect((parseCoreFrame(open()) as OpenFrame).compaction).toBe(false);
	expect(() => parseCoreFrame(open({ compaction: "on" }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"compaction"') }),
	);
});

test("the kernel limits are read whole, and none is no kernel", () => {
	const code_kernel = { memory_mib: 1024, cpu_seconds: 600, detach_ms: 50 };
	expect((parseCoreFrame(open({ code_kernel })) as OpenFrame).code_kernel).toEqual(code_kernel);
	expect((parseCoreFrame(open()) as OpenFrame).code_kernel).toBeUndefined();
	for (const bad of [true, {}, { ...code_kernel, memory_mib: 0 }, { ...code_kernel, cpu_seconds: 1.5 }, { ...code_kernel, detach_ms: "50" }])
		expect(() => parseCoreFrame(open({ code_kernel: bad }))).toThrow(
			expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"code_kernel"') }),
		);
});

test("the tool limit is read in whole seconds, and none is 0", () => {
	expect((parseCoreFrame(open({ tool_limit: 60 })) as OpenFrame).tool_limit).toBe(60);
	expect((parseCoreFrame(open()) as OpenFrame).tool_limit).toBe(0);
});

test.each([
	["a negative limit", -1],
	["a part of a second", 1.5],
	["a limit that is no number", "60"],
])("%s is malformed", (_name, tool_limit) => {
	expect(() => parseCoreFrame(open({ tool_limit }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"tool_limit"') }),
	);
});

test("the result bound is read in whole bytes, and an open without one is malformed", () => {
	expect((parseCoreFrame(open({ result_max: 32_000 })) as OpenFrame).result_max).toBe(32_000);
	expect(() => parseCoreFrame(open({ result_max: undefined }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"result_max"') }),
	);
});

test.each([
	["0", 0],
	["negative", -1],
	["fractional", 1.5],
	["not a number", "32000"],
])("a result bound that is %s is malformed", (_name, result_max) => {
	expect(() => parseCoreFrame(open({ result_max }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"result_max"') }),
	);
});

test.each(["conversation-1", "0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d"])("the session %s is a folder name", session => {
	expect((parseCoreFrame(open({ session })) as OpenFrame).session).toBe(session);
});

test.each(["", ".", "..", "../x", "a/b", "a\\b", "/etc", ".hidden", "a b", "a\u0000b"])(
	"the session %j could leave its folder, so it is malformed",
	session => {
		expect(() => parseCoreFrame(open({ session }))).toThrow(
			expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"session"') }),
		);
	},
);

test("the path a person allowed is kept as an absolute path and is absent by default", () => {
	expect((parseCoreFrame(open()) as OpenFrame).write).toBeUndefined();
	expect((parseCoreFrame(open({ write: "/srv/out.txt" })) as OpenFrame).write).toBe("/srv/out.txt");
});

test.each(["out.txt", "", 1])("the path to write %j is malformed", write => {
	expect(() => parseCoreFrame(open({ write }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"write"') }),
	);
});
