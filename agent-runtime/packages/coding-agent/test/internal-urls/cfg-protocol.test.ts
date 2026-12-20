import { afterEach, describe, expect, it } from "bun:test";
import * as path from "node:path";
import { TempDir } from "@lina-agent-runtime/utils";
import { YAML } from "bun";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import {
	type CfgAppliedChange,
	type CfgChangeRequest,
	CfgProtocolHandler,
	setCfgApprovalHost,
} from "@lina-agent-runtime/coding-agent/internal-urls/cfg-protocol";
import { parseInternalUrl } from "@lina-agent-runtime/coding-agent/internal-urls/parse";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";

import { cfgReadRenderMarkdown, cfgTodoEager } from "@lina-agent-runtime/coding-agent/tools/settings";
import { cfgEditFuzzyMatch } from "@lina-agent-runtime/coding-agent/edit/settings";
import { cfgBashPatterns } from "@lina-agent-runtime/coding-agent/exec/settings";
import { cfgModelRoles } from "@lina-agent-runtime/coding-agent/config/model-settings";
import { cfgSearxngEndpoint } from "@lina-agent-runtime/coding-agent/web/settings";
import type { InternalWriteResult } from "@lina-agent-runtime/coding-agent/internal-urls/types";

function sessionWith(settings: Settings, caller: Partial<ToolSession> = {}): ToolSession {
	return { settings, hasUI: true, settingsApproval: true, taskDepth: 0, ...caller } as unknown as ToolSession;
}

const handler = new CfgProtocolHandler();
const read = (url: string, settings: Settings) =>
	handler.resolve(parseInternalUrl(url), { session: sessionWith(settings) });
const write = (url: string, content: string, settings: Settings, caller?: Partial<ToolSession>) =>
	handler.write(parseInternalUrl(url), content, { session: sessionWith(settings, caller) });
const textOf = (result: InternalWriteResult) => (result.content[0]?.type === "text" ? result.content[0].text : "");

function captureApproval(settings: Settings, answer: "once" | "session" = "once", asked: CfgChangeRequest[] = []) {
	setCfgApprovalHost({
		approve: async request => (asked.push(request), answer),
		applied: () => {},
		persistentSettings: settings,
	});
	return asked;
}

describe("CfgProtocolHandler", () => {
	afterEach(() => setCfgApprovalHost(null));

	it("lists a namespace relative to its prefix and a setting with its source", async () => {
		const settings = Settings.isolated({ "todo.eager": "preferred" });

		const namespace = await read("cfg://todo", settings);
		expect(namespace.content).toContain('eager: "preferred"  # default|preferred|always · default "default"');
		expect(namespace.content).not.toContain("todo:");
		expect(namespace.details?.cfg).toMatchObject({ path: "todo", modified: 1 });

		const leaf = await read("cfg://Todo.Eager", settings);
		expect(leaf.content).toStartWith('todo.eager: "preferred"');
		expect(leaf.content).toContain("source: session override");
	});

	it("redacts credential values", async () => {
		const settings = Settings.isolated({ "auth.broker.token": "sekrit" });
		const resource = await read("cfg://auth", settings);
		expect(resource.content).toContain("token: <redacted>");
		expect(resource.content).not.toContain("sekrit");
	});

	it("refuses writes when no host can ask the user", async () => {
		const settings = Settings.isolated();
		await expect(write("cfg://read/renderMarkdown", "true", settings)).rejects.toThrow("requires user approval");
		expect(cfgReadRenderMarkdown.get(settings)).toBe(false);
	});

	it("refuses subagent and headless writes without prompting the user", async () => {
		const settings = Settings.isolated();
		const asked = captureApproval(settings);

		await expect(write("cfg://read/renderMarkdown", "true", settings, { taskDepth: 1 })).rejects.toThrow(
			"Subagents cannot change settings",
		);
		await expect(
			write("cfg://read/renderMarkdown/save", "true", settings, { settingsApproval: false }),
		).rejects.toThrow("no interactive UI");
		expect(asked).toEqual([]);
		expect(cfgReadRenderMarkdown.get(settings)).toBe(false);
	});

	it("applies a session change only after approval and leaves disk untouched", async () => {
		const settings = Settings.isolated();
		const persistent = Settings.isolated();
		const asked: CfgChangeRequest[] = [];
		const applied: CfgAppliedChange[] = [];
		let allow = false;
		setCfgApprovalHost({
			approve: async request => (asked.push(request), allow ? "once" : "deny"),
			applied: change => applied.push(change),
			persistentSettings: persistent,
		});

		const declined = await write("cfg://read/renderMarkdown", "true", settings);
		expect(declined.details?.cfg?.outcome).toBe("declined");
		expect(cfgReadRenderMarkdown.get(settings)).toBe(false);
		expect(applied).toEqual([]);

		allow = true;
		const result = await write("cfg://read/renderMarkdown", "true", settings);
		expect(result.details?.cfg?.outcome).toBe("applied");
		expect(textOf(result)).toContain("cfg://read/renderMarkdown/save");
		expect(applied).toEqual([{ path: "read.renderMarkdown", value: true, settings, save: false }]);
		expect(cfgReadRenderMarkdown.get(settings)).toBe(true);
		expect(cfgReadRenderMarkdown.isConfigured(persistent)).toBe(false);
		expect(asked).toEqual([
			{ path: "read.renderMarkdown", previous: "false", value: "true", save: false },
			{ path: "read.renderMarkdown", previous: "false", value: "true", save: false },
		]);
	});

	it("stops asking for the rest of the session once the user allows it always", async () => {
		const settings = Settings.isolated();
		const asked = captureApproval(settings, "session");
		const inSession = (sessionId: string) => ({ getSessionId: () => sessionId });

		await write("cfg://read/renderMarkdown", "true", settings, inSession("a"));
		await write("cfg://todo/eager", '"preferred"', settings, inSession("a"));
		expect(cfgTodoEager.get(settings)).toBe("preferred");
		expect(asked.map(request => request.path)).toEqual(["read.renderMarkdown"]);

		// A session-change grant does not cover persisting to config.yml ...
		await write("cfg://todo/eager/save", '"always"', settings, inSession("a"));
		// ... but the grant given on the save prompt covers later saves.
		await write("cfg://read/renderMarkdown/save", "false", settings, inSession("a"));
		expect(cfgReadRenderMarkdown.get(settings)).toBe(false);
		// Nor does any grant carry over to another session.
		await write("cfg://todo/eager", '"default"', settings, inSession("b"));
		expect(asked.map(request => [request.path, request.save])).toEqual([
			["read.renderMarkdown", false],
			["todo.eager", true],
			["todo.eager", false],
		]);
	});

	it("fails an unanswered write without changing anything and asks again next time", async () => {
		const settings = Settings.isolated();
		let answer: "timeout" | "once" = "timeout";
		setCfgApprovalHost({ approve: async () => answer, applied: () => {}, persistentSettings: settings });

		await expect(write("cfg://read/renderMarkdown", "true", settings)).rejects.toThrow();
		expect(cfgReadRenderMarkdown.get(settings)).toBe(false);

		answer = "once";
		const retried = await write("cfg://read/renderMarkdown", "true", settings);
		expect(retried.details?.cfg?.outcome).toBe("applied");
	});

	it("refuses a session change an environment variable overrides without asking the user", async () => {
		const settings = Settings.isolated();
		const asked = captureApproval(Settings.isolated());
		const previous = Bun.env.PI_EDIT_FUZZY;
		Bun.env.PI_EDIT_FUZZY = "1";
		try {
			await expect(write("cfg://edit/fuzzyMatch", "false", settings)).rejects.toThrow("PI_EDIT_FUZZY");
			expect(asked).toEqual([]);
			expect(cfgEditFuzzyMatch.provenance(settings)).toBe("env");
			expect(cfgEditFuzzyMatch.get(settings)).toBe(true);
		} finally {
			if (previous === undefined) delete Bun.env.PI_EDIT_FUZZY;
			else Bun.env.PI_EDIT_FUZZY = previous;
		}
	});

	it("asks normally for writes a fallback environment variable only defaults", async () => {
		const settings = Settings.isolated();
		const asked = captureApproval(settings);
		const previous = Bun.env.SEARXNG_ENDPOINT;
		Bun.env.SEARXNG_ENDPOINT = "http://env.example";
		try {
			const session = await write("cfg://searxng/endpoint", '"http://session.example"', settings);
			expect(session.details?.cfg).toMatchObject({ outcome: "applied" });
			expect(cfgSearxngEndpoint.get(settings)).toBe("http://session.example");

			await write("cfg://searxng/endpoint/save", '"http://saved.example"', settings);
			expect(cfgSearxngEndpoint.get(settings)).toBe("http://saved.example");
			expect(asked).toHaveLength(2);
			expect(asked.map(request => request.shadowedBy)).toEqual([undefined, undefined]);
		} finally {
			if (previous === undefined) delete Bun.env.SEARXNG_ENDPOINT;
			else Bun.env.SEARXNG_ENDPOINT = previous;
		}
	});

	it("writes a record as a patch naming only the entries it changes", async () => {
		const settings = Settings.isolated();
		cfgModelRoles.set(settings, { default: "anthropic/a", smol: "anthropic/s" });
		const asked = captureApproval(settings);

		const session = await write("cfg://modelRoles", '{"plan":"anthropic/p"}', settings);
		expect(asked[0]).toMatchObject({ previous: '{"plan":null}', value: '{"plan":"anthropic/p"}' });
		expect(session.details?.cfg?.effective).toBeUndefined();
		expect(cfgModelRoles.get(settings)).toEqual({ default: "anthropic/a", smol: "anthropic/s", plan: "anthropic/p" });

		// The restore patch the result offers drops the session-only entry again.
		await write("cfg://modelRoles", '{"plan":null}', settings);
		expect(cfgModelRoles.get(settings)).toEqual({ default: "anthropic/a", smol: "anthropic/s" });

		// A session override cannot remove an entry the config supplies, so the user is not asked.
		await expect(write("cfg://modelRoles", '{"smol":null}', settings)).rejects.toThrow("cfg://modelRoles/save");
		expect(asked).toHaveLength(2);

		const saved = await write("cfg://modelRoles/save", '{"smol":null,"plan":"anthropic/c"}', settings);
		expect(saved.details?.cfg?.previous).toBe('{"smol":"anthropic/s","plan":null}');
		expect(cfgModelRoles.get(settings)).toEqual({ default: "anthropic/a", plan: "anthropic/c" });
		// The global config kept the entry the patch did not name.
		cfgModelRoles.clearOverride(settings);
		expect(cfgModelRoles.get(settings)).toEqual({ default: "anthropic/a", plan: "anthropic/c" });
	});

	it("reports a saved value a project layer still overrides", async () => {
		const settings = Settings.isolated();
		settings.setProjectModelRole("default", "anthropic/project");
		const asked = captureApproval(settings);

		const shadowed = await write("cfg://modelRoles/save", '{"default":"anthropic/global"}', settings);
		expect(asked[0]?.shadowedBy).toContain("project config");
		expect(shadowed.details?.cfg?.effective).toContain("anthropic/project");
		expect(textOf(shadowed)).toContain("project config takes precedence");

		// A key the project layer does not set applies despite the layer owning the record.
		const applied = await write("cfg://modelRoles/save", '{"smol":"anthropic/global"}', settings);
		expect(asked[1]?.shadowedBy).toBeUndefined();
		expect(applied.details?.cfg?.effective).toBeUndefined();

		// Replacing a key the global config supplies is not shadowed, though the project layer owns the record.
		await write("cfg://modelRoles/save", '{"smol":"anthropic/next"}', settings);
		expect(asked[2]?.shadowedBy).toBeUndefined();
		expect(cfgModelRoles.get(settings)).toMatchObject({ default: "anthropic/project", smol: "anthropic/next" });
	});

	it("reports a saved bash.patterns list as applied under project rules that prepend to it", async () => {
		await using dir = TempDir.createSync("@omp-cfg-merged-list-");
		const agentDir = path.join(dir.path(), "agent");
		const projectDir = path.join(dir.path(), "project");
		const resetDir = path.join(dir.path(), "reset");
		await Bun.write(
			path.join(projectDir, ".omp", "config.yml"),
			YAML.stringify({ bash: { patterns: [{ match: "make *", approval: "allow" }] } }),
		);
		await Bun.write(path.join(resetDir, ".omp", "config.yml"), YAML.stringify({ bash: { patterns: [] } }));
		const asked: CfgChangeRequest[] = [];
		const approveAll = (settings: Settings) => captureApproval(settings, "once", asked);

		const settings = await Settings.loadIsolated({ cwd: projectDir, agentDir });
		approveAll(settings);
		const saved = await write("cfg://bash/patterns/save", '[{"match":"git *","approval":"allow"}]', settings);
		expect(asked[0]?.shadowedBy).toBeUndefined();
		expect(saved.details?.cfg?.effective).toBeUndefined();
		expect(textOf(saved)).not.toContain("Effective value is still");
		expect(cfgBashPatterns.get(settings)).toEqual([
			{ match: "make *", approval: "allow" },
			{ match: "git *", approval: "allow" },
		]);

		// A project `[]` resets the list, so the saved global rules do not take effect there.
		const reset = await Settings.loadIsolated({ cwd: resetDir, agentDir });
		approveAll(reset);
		const shadowed = await write("cfg://bash/patterns/save", '[{"match":"ls *","approval":"allow"}]', reset);
		expect(asked[1]?.shadowedBy).toContain("project config");
		expect(textOf(shadowed)).toContain("project config takes precedence");
		expect(cfgBashPatterns.get(reset)).toEqual([]);
	});

	it("persists /save writes to the host settings and mirrors them into a separate session instance", async () => {
		const settings = Settings.isolated();
		const persistent = Settings.isolated();
		const applied: Settings[] = [];
		setCfgApprovalHost({
			approve: async () => "once",
			applied: change => applied.push(change.settings),
			persistentSettings: persistent,
		});

		await write("cfg://todo/eager/save", '"always"', settings);
		expect(cfgTodoEager.get(persistent)).toBe("always");
		expect(cfgTodoEager.provenance(persistent)).toBe("global");
		expect(cfgTodoEager.get(settings)).toBe("always");
		expect(applied).toHaveLength(2);
		expect(applied[0]).toBe(persistent);
		expect(applied[1]).toBe(settings);
	});

	it("rejects namespace targets and values outside the schema before asking", async () => {
		const settings = Settings.isolated();
		const asked = captureApproval(settings);

		await expect(write("cfg://read", "true", settings)).rejects.toThrow("is a namespace");
		await expect(write("cfg://todo/eager", "7", settings)).rejects.toThrow(
			"Valid values: default, preferred, always",
		);
		await expect(write("cfg://read/rnderMarkdown", "true", settings)).rejects.toThrow("Similar: read.renderMarkdown");
		expect(asked).toEqual([]);
	});
});
