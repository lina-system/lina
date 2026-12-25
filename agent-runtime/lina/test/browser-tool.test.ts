/** The `browser` tool: offered only when `open` names a browser host, and each call goes to that host (docs/core/engine.md). */
import { afterEach, expect, spyOn, test, vi } from "bun:test";
import { createBrowserTool } from "../../packages/coding-agent/src/tools/browser";
import { type OpenFrame, parseCoreFrame } from "../frames";
import { call, makeLayout, modelSpec, openFrame, say, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

interface HostCall {
	path: string;
	body: unknown;
}
let calls: HostCall[] = [];
let answer: () => Response = () => Response.json({ kind: "result", text: "ok" });
const host = Bun.serve({
	port: 0,
	async fetch(request) {
		calls.push({ path: new URL(request.url).pathname, body: await request.json() });
		return answer();
	},
});
afterEach(() => {
	vi.restoreAllMocks();
	calls = [];
	answer = () => Response.json({ kind: "result", text: "ok" });
});

const RUN = "run-1/a.b";
const browser = { url: `http://127.0.0.1:${host.port}/`, run: RUN };
const toolsOffered = (body: ChatBody) => (body.tools ?? []).map(t => t.function.name);
const lastToolResult = () =>
	JSON.stringify(
		h.recorder.chatBodies
			.at(-1)!
			.messages.filter(m => m.role === "tool")
			.at(-1),
	);

async function drive(args: Record<string, unknown>, extra: Record<string, unknown> = {}) {
	// The harness sends the engine's outbound traffic to the recorder; the fake host is local, so it goes direct.
	const engine = await h.start(await makeLayout(), { NO_PROXY: "127.0.0.1", no_proxy: "127.0.0.1" });
	engine.send(openFrame(h.recorder, { browser, ...extra }));
	h.recorder.script(call("browser", args), { text: "Done." });
	engine.send(say("Look at the page."));
	const turn = await engine.driveTurn();
	return { engine, ...turn };
}

test("a session opened without a browser host offers no browser tool", async () => {
	const engine = await h.open(await makeLayout());
	engine.send(say("Hello."));
	await engine.untilSettled();
	expect(toolsOffered(h.recorder.chatBodies[0]!)).not.toContain("browser");
}, 90_000);

test("a browser call is asked about, then sent once to the host as the model wrote it", async () => {
	const args = { action: "click", ref: "e12" };
	const { asked, settled } = await drive(args);
	expect(settled).toMatchObject({ outcome: "completed" });
	expect(toolsOffered(h.recorder.chatBodies[0]!)).toContain("browser");
	expect(asked).toHaveLength(1);
	expect(asked[0]).toMatchObject({ tool: "browser", arguments: args, tier: "write" });
	expect(calls).toEqual([{ path: `/v1/runs/${encodeURIComponent(RUN)}/call`, body: args }]);
}, 90_000);

test("a snapshot can name the revision it compares with, and reaches the host as written", async () => {
	const args = { action: "snapshot", scope: "main", base_revision: "r3" };
	const { asked } = await drive(args);
	expect(asked[0]).toMatchObject({ tool: "browser", arguments: args, tier: "read" });
	expect(calls.map(c => c.body)).toEqual([args]);
}, 90_000);

test("the host's text reaches the model, and is asked of the core as outside text", async () => {
	answer = () => Response.json({ kind: "snapshot", text: "heading [ref=e1] Welcome" });
	const { engine } = await drive({ action: "snapshot" });
	expect(lastToolResult()).toContain("heading [ref=e1] Welcome");
	expect(engine.framesOf("mask").find(m => (m.texts as string[]).includes("heading [ref=e1] Welcome"))).toMatchObject({
		quote: { source: "browser", count: 1 },
	});
}, 90_000);

test("an image from the host reaches a model that takes images", async () => {
	answer = () =>
		Response.json({ kind: "result", text: "shot", image: { mime: "image/png", data: PNG, width: 1, height: 1 } });
	await drive({ action: "screenshot" }, { models: [modelSpec(h.recorder, { images: true })] });
	expect(JSON.stringify(h.recorder.chatBodies.at(-1)!.messages)).toContain("image_url");
}, 90_000);

test("a 422 from the host is a tool error carrying the host's text", async () => {
	answer = () => Response.json({ error: "no element has ref e99" }, { status: 422 });
	const { settled } = await drive({ action: "click", ref: "e99" });
	expect(settled).toMatchObject({ outcome: "completed" });
	expect(lastToolResult()).toContain("no element has ref e99");
}, 90_000);

test("any other status is reported as a host failure", async () => {
	answer = () => new Response("boom", { status: 502 });
	await drive({ action: "tabs" });
	expect(lastToolResult()).toContain("browser host failed with status 502");
}, 90_000);

test("a host failure is masked before its text is cut", async () => {
	const secret = "Qz7vKx2WmR9tLp4Yc8Hd";
	answer = () => new Response(`${"x".repeat(490)}${secret} end`, { status: 502 });
	const engine = await h.start(await makeLayout(), { NO_PROXY: "127.0.0.1", no_proxy: "127.0.0.1" });
	engine.masks = texts => texts.map(text => text.replaceAll(secret, "#"));
	engine.send(openFrame(h.recorder, { browser }));
	h.recorder.script(call("browser", { action: "tabs" }), { text: "Done." });
	engine.send(say("Look at the page."));
	await engine.driveTurn();
	expect(lastToolResult()).toContain("xxx# end");
	expect(lastToolResult()).not.toContain(secret.slice(0, 5));
}, 90_000);

test("a body that is not the host's JSON is a host failure, whatever the status", async () => {
	for (const status of [200, 422]) {
		answer = () => new Response("<html>proxy error</html>", { status });
		await drive({ action: "tabs" });
		expect(lastToolResult()).toContain("The browser host failed");
		expect(lastToolResult()).not.toContain("proxy error");
	}
}, 120_000);

test("a screenshot is read-only unless it saves a file", async () => {
	const looking = await drive({ action: "screenshot" });
	expect(looking.asked[0]).toMatchObject({ tool: "browser", tier: "read" });
	const saving = await drive({ action: "screenshot", save: "page.png" });
	expect(saving.asked[0]).toMatchObject({ tool: "browser", tier: "write" });
}, 120_000);

test("reading the desktop tree is read-only, and sending desktop input or handing off is not", async () => {
	const looking = await drive({ action: "desktop_tree" });
	expect(looking.asked[0]).toMatchObject({ tool: "browser", tier: "read" });
	const acting = await drive({ action: "desktop_key", key: "ctrl+s" });
	expect(acting.asked[0]).toMatchObject({ tool: "browser", tier: "write" });
	const handing = await drive({ action: "hand_off", reason: "type the passphrase" });
	expect(handing.asked[0]).toMatchObject({ tool: "browser", tier: "write" });
}, 180_000);

test("an approval is read-only and reaches the host as written", async () => {
	const args = { action: "approve", act: "delete invoice", detail: "INV-7 is a duplicate" };
	const { asked } = await drive(args);
	expect(asked[0]).toMatchObject({ tool: "browser", arguments: args, tier: "read" });
	expect(calls.map(c => c.body)).toEqual([args]);
}, 90_000);

test("opening and closing a persistent profile changes state, and reaches the host as written", async () => {
	for (const args of [
		{ action: "profile", name: "work", persistent: true },
		{ action: "close_profile", name: "work" },
	]) {
		calls = [];
		const { asked } = await drive(args);
		expect(asked[0]).toMatchObject({ tool: "browser", arguments: args, tier: "write" });
		expect(calls.map(c => c.body)).toEqual([args]);
	}
}, 120_000);

test("an approval waits for a person as long as a hand-off does", async () => {
	const timeouts = spyOn(AbortSignal, "timeout");
	const tool = createBrowserTool(browser);
	for (const action of ["snapshot", "hand_off", "approve"]) {
		await tool.execute("call", { action } as never, undefined, undefined as never, undefined);
	}
	const [looking, handing, approving] = timeouts.mock.calls.map(([ms]) => ms);
	expect(approving).toBe(handing!);
	expect(approving).toBeGreaterThan(looking!);
});

test("an action the host may hold for an approval waits for a person as long as an approval does", async () => {
	const timeouts = spyOn(AbortSignal, "timeout");
	const tool = createBrowserTool(browser);
	const gated = ["open", "goto", "click", "click_at", "fill", "select", "press"];
	for (const action of ["approve", ...gated]) {
		await tool.execute("call", { action } as never, undefined, undefined as never, undefined);
	}
	const [approving, ...waits] = timeouts.mock.calls.slice(-1 - gated.length).map(([ms]) => ms);
	expect(waits).toEqual(gated.map(() => approving!));
});

const frame = (browser: unknown) =>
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
		subagents: { depth: 1, at_once: 4, answers: 30, turn_requests: 120 },
		agents: [],
		browser,
	});

test("an open names a browser host by an http url and a run id", () => {
	expect((parseCoreFrame(frame({ url: "https://host.example:9000", run: "a-b_c/d.e" })) as OpenFrame).browser).toEqual(
		{
			url: "https://host.example:9000",
			run: "a-b_c/d.e",
		},
	);
});

test.each([
	["a url that is not http", { url: "ftp://host.example", run: "r" }, '"url"'],
	["a url that is not a url", { url: "host", run: "r" }, '"url"'],
	["no run", { url: "http://host.example" }, '"run"'],
	["an empty run", { url: "http://host.example", run: "" }, '"run"'],
	["a run with a space", { url: "http://host.example", run: "a b" }, '"run"'],
	["a run with a query", { url: "http://host.example", run: "a?b" }, '"run"'],
	["a run named .", { url: "http://host.example", run: "." }, '"run"'],
	["a run named ..", { url: "http://host.example", run: ".." }, '"run"'],
	["a url with a query", { url: "http://host.example/?a=1", run: "r" }, '"url"'],
	["a url with a fragment", { url: "http://host.example/#a", run: "r" }, '"url"'],
	["a run of 201 characters", { url: "http://host.example", run: "r".repeat(201) }, '"run"'],
	["a browser that is no object", "http://host.example", '"browser"'],
])("%s is malformed", (_name, browser, problem) => {
	expect(() => parseCoreFrame(frame(browser))).toThrow(
		expect.objectContaining({ errorName: "malformed", message: expect.stringContaining(problem) }),
	);
});
