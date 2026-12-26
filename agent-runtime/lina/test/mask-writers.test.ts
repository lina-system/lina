/** Which files the mask extension rewrites, and when, driven through the events the engine sends it. */
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { ExtensionFactory } from "../../packages/coding-agent/src/extensibility/extensions/types";
import type { EngineFrame, MaskedFrame } from "../frames";
import { createMaskExtension, Replies } from "../host-tools";
import type { SessionFolderGuard } from "../session-guard";

type Handler = (event: Record<string, unknown>, ctx: Record<string, unknown>) => unknown;

/** The core, answering each text a second later than asked, and noting when each answer came. */
class SlowCore extends Replies<MaskedFrame> {
	readonly answered: string[] = [];
	constructor(private readonly delayMs: number) { super("m"); }
	override async request(build: (id: string) => EngineFrame): Promise<MaskedFrame> {
		const { texts = [] } = build("m1") as { texts?: string[] };
		await Bun.sleep(this.delayMs);
		this.answered.push("answered");
		return { type: "masked", id: "m1", texts: texts.map(t => t.replaceAll("RAW", "MASKED")) };
	}
}

let folder: string;
beforeEach(async () => { folder = await fs.mkdtemp(path.join(os.tmpdir(), "lina-writers-")); });
afterEach(() => fs.rm(folder, { recursive: true, force: true }));

/** The extension's events, as the engine sends them for a call of `agent`. */
interface Events {
	begin(agent: string, call: string, toolName?: string): Promise<unknown>;
	result(agent: string, call: string, more?: Record<string, unknown>): Promise<unknown>;
	executionEnd(agent: string, call: string): Promise<unknown>;
	agentEnd(agent: string): Promise<unknown>;
}

function extension(core: SlowCore, guard?: SessionFolderGuard, resultWaitMs?: number): Events {
	const handlers = new Map<string, Handler>();
	const factory: ExtensionFactory = createMaskExtension(new Set(["search"]), core, new Map(), new Set(), guard, resultWaitMs);
	factory({ on: (name: string, handler: Handler) => void handlers.set(name, handler) } as never);
	const ctx = (agent: string) => ({ agent: { id: agent }, sessionManager: { getArtifactsDir: () => folder } });
	const fire = (name: string, agent: string, event: Record<string, unknown>) => Promise.resolve(handlers.get(name)!(event, ctx(agent)));
	return {
		begin: (agent: string, call: string, toolName = "bash") => fire("tool_call", agent, { toolName, toolCallId: call }),
		result: (agent: string, call: string, more = {}) => fire("tool_result", agent, { toolName: "bash", toolCallId: call, content: [{ type: "text", text: "ok" }], ...more }),
		executionEnd: (agent: string, call: string) => fire("tool_execution_end", agent, { toolName: "bash", toolCallId: call }),
		agentEnd: (agent: string) => fire("agent_end", agent, {}),
	};
}
const read = (name: string) => Bun.file(path.join(folder, name)).text();
const write = (name: string, text: string) => Bun.write(path.join(folder, name), text);

describe("a call of one agent and a call of another that carry the same id", () => {
	test("both have the files they wrote masked", async () => {
		const events = extension(new SlowCore(5));
		await events.begin("Main", "call_0");
		await write("main.txt", "RAW from the session");
		await Bun.sleep(5);
		await events.begin("Sub", "call_0");
		await write("sub.txt", "RAW from the subagent");
		await events.result("Main", "call_0");
		await events.result("Sub", "call_0");
		expect([await read("main.txt"), await read("sub.txt")]).toEqual(["MASKED from the session", "MASKED from the subagent"]);
	});
});

describe("a file a running call appends to", () => {
	test("is not rewritten when another call ends, and holds all it wrote when its own call ends", async () => {
		const events = extension(new SlowCore(60));
		await events.begin("Sub1", "call_0");
		await events.begin("Sub2", "call_0");
		await write("shared.txt", "RAW first part");
		const first = events.result("Sub1", "call_0");
		await Bun.sleep(20);
		await fs.appendFile(path.join(folder, "shared.txt"), " SECOND PART");
		await first;
		await events.result("Sub2", "call_0");
		expect(await read("shared.txt")).toBe("MASKED first part SECOND PART");
	});

	test("is not rewritten under a call that begins while the files of the last one are masked", async () => {
		const core = new SlowCore(60);
		const events = extension(core);
		await events.begin("Main", "call_0");
		await write("saved.txt", "RAW saved");
		const ending = events.result("Main", "call_0");
		await Bun.sleep(10);
		let began = false;
		const next = events.begin("Main", "call_1").then(() => { began = true; core.answered.push("began"); });
		await Bun.sleep(10);
		expect(began).toBe(false);
		await ending;
		await next;
		expect(core.answered.slice(-2)).toEqual(["answered", "began"]);
		expect(await read("saved.txt")).toBe("MASKED saved");
	});
});

describe("a call that never gets a result", () => {
	test.each([
		["its execution ends", (events: Events) => events.executionEnd("Main", "call_0")],
		["its agent's run ends", (events: Events) => events.agentEnd("Main")],
	])("does not stop later files from being masked once %s", async (_name, end) => {
		const events = extension(new SlowCore(5));
		await events.begin("Main", "call_0");
		await write("stopped.txt", "RAW stopped");
		await end(events);
		expect(await read("stopped.txt")).toBe("MASKED stopped");
		await events.begin("Main", "call_1");
		await write("later.txt", "RAW later");
		await events.result("Main", "call_1");
		expect(await read("later.txt")).toBe("MASKED later");
	});

	test("a task call is not counted, since it writes nothing and runs as long as its subagents", async () => {
		const events = extension(new SlowCore(5));
		await events.begin("Main", "call_task", "task");
		await events.begin("Sub", "call_0");
		await write("sub.txt", "RAW sub");
		await events.result("Sub", "call_0");
		expect(await read("sub.txt")).toBe("MASKED sub");
	});
});

describe("a result that holds an image and no text", () => {
	const image = { type: "image", data: "AAAA", mimeType: "image/png" };

	test("has its details masked, and keeps the image", async () => {
		const events = extension(new SlowCore(0));
		expect(await events.result("Main", "call_0", { content: [image], details: { path: "RAW.png" } })).toEqual({ content: [image], details: { path: "MASKED.png" } });
	});

	test("loses its details and the image when the core does not mask them", async () => {
		const core = new SlowCore(0);
		core.request = () => Promise.reject(new Error("no answer"));
		const answer = await extension(core).result("Main", "call_0", { content: [image], details: { path: "RAW.png" } });
		expect(answer).toMatchObject({ details: {}, isError: true });
		expect(JSON.stringify(answer)).not.toContain("RAW");
	});
});

describe("a result whose mask step does not end well", () => {
	const RAW_RESULT = { content: [{ type: "text", text: "RAW text" }], details: { path: "RAW.txt" } };
	const hidden = (answer: unknown) => {
		expect(answer).toMatchObject({ details: {}, isError: true });
		expect(JSON.stringify(answer)).not.toContain("RAW");
	};

	test("is not shown when the files the command wrote are not masked in time", async () => {
		const guard = { withWrite: () => new Promise<never>(() => {}) } as unknown as SessionFolderGuard;
		const events = extension(new SlowCore(0), guard, 50);
		await events.begin("Main", "call_0");
		await write("written.txt", "RAW from the command");
		hidden(await events.result("Main", "call_0", RAW_RESULT));
	}, 5_000);

	test("is not shown when its details cannot be read", async () => {
		const details = { get path(): string { throw new Error("RAW"); } };
		hidden(await extension(new SlowCore(0)).result("Main", "call_0", { ...RAW_RESULT, details }));
	});
});
