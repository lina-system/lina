import { afterEach, describe, expect, it, vi } from "bun:test";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { toolCommandNames } from "@lina-agent-runtime/coding-agent/exec/tool-command-host";
import { createTools, type ToolSession } from "@lina-agent-runtime/coding-agent/tools";

function createTestSession(overrides: Partial<ToolSession> = {}, settings: Record<string, unknown> = {}): ToolSession {
	return {
		cwd: "/tmp/test",
		hasUI: false,
		getSessionFile: () => null,
		getSessionSpawns: () => "*",
		settings: Settings.isolated({
			"dev.autoqa": false,
			"bashInterceptor.enabled": true,
			...settings,
		}),
		...overrides,
	};
}

/** Names of the tools created for a fresh session. */
async function toolNames(
	overrides: Partial<ToolSession> = {},
	settings: Record<string, unknown> = {},
	requested?: string[],
): Promise<string[]> {
	return (await createTools(createTestSession(overrides, settings), requested)).map(tool => tool.name);
}

describe("createTools", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("creates all builtin tools by default", async () => {
		// Tool-command mounting (default-on) would move discoverables like web_search into bash commands.
		const names = await toolNames({}, { "tools.commands": false });
		for (const name of ["bash", "read", "edit", "write", "grep", "glob", "task", "todo", "web_search", "wait"]) {
			expect(names).toContain(name);
		}
		expect(names).not.toContain("fetch");
		expect(names).not.toContain("vim");
	});

	it.each<[string, Partial<ToolSession>, Record<string, unknown>, string[], string[]]>([
		["normalizes legacy names", {}, { "astGrep.enabled": false }, ["search", "glob", "grep"], ["grep", "glob"]],
		["lowercases a requested subset", {}, {}, ["Read", "Write"], ["read", "write"]],
		["includes hidden tools when requested", {}, {}, ["yield"], ["yield"]],
		["drops a requested disabled builtin", {}, { "bash.enabled": false }, ["bash", "read"], ["read"]],
	])("%s", async (_name, overrides, settings, requested, expected) => {
		expect(await toolNames(overrides, settings, requested)).toEqual(expected);
	});

	it("keeps an explicit tool list top-level when it omits bash", async () => {
		const session = createTestSession();
		const tools = await createTools(session, ["read", "write"]);
		expect(session.toolCommands).toBeUndefined();
		expect(tools.map(tool => tool.name)).toEqual(["read", "write"]);
	});

	it("updates an already-created yield tool to the active workpool key schema", async () => {
		let items: Array<{ id: string; index: number }> = [];
		const tools = await createTools(
			createTestSession({ requireYieldTool: true, getWorkPoolYieldItems: () => items }),
		);
		const yieldTool = tools.find(tool => tool.name === "yield")!;
		expect(Reflect.get(yieldTool.parameters, "properties")).toHaveProperty("type");
		expect(Reflect.get(yieldTool.parameters, "properties")).not.toHaveProperty("key");

		items = [{ id: "pool#1", index: 1 }];
		expect(Reflect.get(yieldTool.parameters, "required")).toEqual(["key"]);
		const properties = Reflect.get(yieldTool.parameters, "properties");
		expect(properties).toHaveProperty("key");
		expect(properties).not.toHaveProperty("type");
	});

	it("gives yield sessions yield but not todo, unless prewalk is armed", async () => {
		// The prewalk plan nudge + todo gate need the child to commit its own todo list before the model hand-off.
		const subagent = await toolNames({ requireYieldTool: true });
		expect(subagent).toContain("yield");
		expect(subagent).not.toContain("todo");
		expect(await toolNames({ requireYieldTool: true, prewalkArmed: true })).toContain("todo");
	});

	it("filters disabled builtin tools by settings", async () => {
		const disabled = ["glob", "grep", "bash", "web_search"];
		const names = await toolNames({}, Object.fromEntries(disabled.map(name => [`${name}.enabled`, false])));
		for (const name of ["bash", "glob", "grep", "web_search"]) {
			expect(names).not.toContain(name);
		}
	});

	// Auto-QA sends reports to a third party's collector, so LINA keeps it off in code: no setting or env can offer it.
	it("never offers report_issue, even with dev.autoqa and PI_AUTO_QA on", async () => {
		const previous = Bun.env.PI_AUTO_QA;
		Bun.env.PI_AUTO_QA = "1";
		try {
			const topLevel = createTestSession({}, { "dev.autoqa": true });
			expect((await createTools(topLevel, ["read"])).map(tool => tool.name)).toEqual(["read"]);

			const withBash = createTestSession({}, { "dev.autoqa": true });
			expect((await createTools(withBash, ["bash", "read"])).map(tool => tool.name)).not.toContain("report_issue");
			expect(toolCommandNames(withBash)).not.toContain("report_issue");
		} finally {
			if (previous === undefined) delete Bun.env.PI_AUTO_QA;
			else Bun.env.PI_AUTO_QA = previous;
		}
	});

	it("records active tools on the original session object", async () => {
		const session = createTestSession();
		await createTools(session, ["bash"]);
		expect(session.isToolActive?.("bash")).toBe(true);
		expect(session.isToolActive?.("read")).toBe(false);
	});

	it("grants wait to subagents when explicitly requested", async () => {
		const settings = { "async.enabled": true };
		expect(await toolNames({}, settings, ["read", "wait"])).toContain("wait");
		expect(await toolNames({ taskDepth: 1 }, settings, ["read", "wait"])).toContain("wait");
	});
});
