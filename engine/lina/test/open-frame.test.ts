/** What the engine takes and refuses in `open`'s `mcp_servers`, `tool_limit` and `env` (docs/core/engine.md). */
import { expect, test } from "bun:test";
import * as path from "node:path";
import { type OpenFrame, parseCoreFrame } from "../frames";

const open = (...mcp_servers: unknown[]) =>
	JSON.stringify({
		type: "open",
		version: 1,
		system_prompt: "",
		tools: [],
		models: [],
		model: "m",
		effort: "none",
		session: "conversation-1",
		mcp_servers,
	});
const stdio = { name: "notes", command: "notes-mcp" };
const http = { name: "tracker", url: "http://127.0.0.1:4100/mcp" };

test("both kinds of server are read with what they carry", () => {
	const servers = [
		{ ...stdio, args: ["--read-only"], env: { DIR: "/srv" }, timeout_ms: 10 },
		{ ...http, headers: { Authorization: "invented-key" } },
	];
	expect((parseCoreFrame(open(...servers)) as OpenFrame).mcp_servers).toEqual(servers);
});

test.each([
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
])("%s is malformed", (_name, servers, problem) => {
	expect(() => parseCoreFrame(open(...(servers as unknown[])))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining(problem as string) }),
	);
});

test("the example open line of the protocol document is accepted", async () => {
	const doc = await Bun.file(path.join(import.meta.dir, "..", "..", "..", "docs", "core", "engine.md")).text();
	const line = doc.split("\n").find(text => text.startsWith('{"type":"open"'))!;
	const parsed = parseCoreFrame(line) as OpenFrame;
	expect(parsed.mcp_servers.map(server => server.name)).toEqual(["notes", "tracker"]);
	expect(parsed.env).toEqual({ DEPLOY_TOKEN: "invented-token" });
});

const withEnv = (env: unknown) => JSON.stringify({ ...JSON.parse(open()), env });

test("env is read as names to values, and none is an empty one", () => {
	expect((parseCoreFrame(withEnv({ DEPLOY_TOKEN: "invented-token" })) as OpenFrame).env).toEqual({
		DEPLOY_TOKEN: "invented-token",
	});
	expect((parseCoreFrame(open()) as OpenFrame).env).toEqual({});
});

test.each([
	["a list", ["DEPLOY_TOKEN"]],
	["a value that is no string", { DEPLOY_TOKEN: 1 }],
])("an env that is %s is malformed", (_name, env) => {
	expect(() => parseCoreFrame(withEnv(env))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"env"') }),
	);
});

test("the tool limit is read in whole seconds, and none is 0", () => {
	const limited = { ...JSON.parse(open()), tool_limit: 60 };
	expect((parseCoreFrame(JSON.stringify(limited)) as OpenFrame).tool_limit).toBe(60);
	expect((parseCoreFrame(open()) as OpenFrame).tool_limit).toBe(0);
});

test.each([
	["a negative limit", -1],
	["a part of a second", 1.5],
	["a limit that is no number", "60"],
])("%s is malformed", (_name, tool_limit) => {
	expect(() => parseCoreFrame(JSON.stringify({ ...JSON.parse(open()), tool_limit }))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining('"tool_limit"') }),
	);
});
