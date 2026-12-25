import { afterEach, describe, expect, it, vi } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { Model } from "@lina-agent-runtime/ai";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import type { ModelRegistry } from "@lina-agent-runtime/coding-agent/config/model-registry";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { AgentRegistry } from "@lina-agent-runtime/coding-agent/registry/agent-registry";
import * as sdkModule from "@lina-agent-runtime/coding-agent/sdk";
import type { AgentSession, AgentSessionEvent } from "@lina-agent-runtime/coding-agent/session/agent-session";
import { getRetryFallbackRole } from "@lina-agent-runtime/coding-agent/session/retry-fallback-chains";
import {
	runSubagentFollowUpTurn,
	runSubprocess,
	subagentRetryFallbackRole,
} from "@lina-agent-runtime/coding-agent/task/executor";
import * as executorModule from "@lina-agent-runtime/coding-agent/task/executor";
import { TaskTool } from "@lina-agent-runtime/coding-agent/task/index";
import { Semaphore } from "@lina-agent-runtime/coding-agent/task/parallel";
import type { AgentProgress } from "@lina-agent-runtime/coding-agent/task/task-details";
import { applyNestedPatches } from "@lina-agent-runtime/coding-agent/task/worktree";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";
import { logger } from "@lina-agent-runtime/utils";
import { createSessionDefaults } from "../helpers/session-defaults";
import { fakeSession, sessionResult, taskAgent, yieldEnd } from "../helpers/ucodingagen9";

afterEach(() => {
	vi.restoreAllMocks();
});

const sonnet = (): Model => {
	const m = getBundledModel("anthropic", "claude-sonnet-4-5");
	if (!m) throw new Error("missing anthropic/claude-sonnet-4-5");
	return m;
};
const gpt4o = (): Model => {
	const m = getBundledModel("openai", "gpt-4o");
	if (!m) throw new Error("missing openai/gpt-4o");
	return m;
};
const proxySonnet = (): Model => ({ ...sonnet(), provider: "proxy", id: "claude-sonnet-4-5" });

function makeRegistry(models: Model[], missingAuthProviders: string[] = []): ModelRegistry {
	return {
		authStorage: {},
		refresh: async () => {},
		refreshInBackground: () => {},
		awaitBackgroundRefresh: async () => {},
		getAvailable: () => models,
		getAll: () => models,
		getApiKey: async (m: Model) => (missingAuthProviders.includes(m.provider) ? undefined : "test-key"),
		hasConfiguredAuth: (m: Model) => !missingAuthProviders.includes(m.provider),
		find: (provider: string, id: string) => models.find(m => m.provider === provider && m.id === id),
	} as unknown as ModelRegistry;
}

async function runAliasCase(opts: {
	id: string;
	agentModel: string;
	roleDef: string;
	models?: Model[];
	settingsPatch?: Record<string, unknown>;
	missingAuthProviders?: string[];
	parentActiveModelPattern?: string;
	parentActiveProvider?: string;
	exactOnly?: boolean;
}) {
	const models = opts.models ?? [sonnet(), gpt4o()];
	const settings = Settings.isolated({
		"task.maxRecursionDepth": 1,
		"task.perCallModel": "on",
		"task.perCallModelAllow": ["anthropic/claude-sonnet-4-5", "proxy/claude-sonnet-4-5", "openai/gpt-4o"],
		modelRoles: { combo: opts.roleDef },
		"retry.fallbackChains": { combo: ["openai/gpt-4o"] },
		...opts.settingsPatch,
	});
	const captured: { installedEntry: unknown; pickedModel: string | null } = {
		installedEntry: null,
		pickedModel: null,
	};
	const fake = fakeSession({ onPrompt: f => f.emit(yieldEnd()) });
	vi.spyOn(sdkModule, "createAgentSession").mockImplementation(async (createOpts = {}) => {
		captured.pickedModel = createOpts.model ? `${createOpts.model.provider}/${createOpts.model.id}` : null;
		const role = subagentRetryFallbackRole(opts.id);
		captured.installedEntry = createOpts.settings ? (getRetryFallbackRole(createOpts.settings, role) ?? null) : null;
		return sessionResult(fake.session);
	});
	const res = await runSubprocess({
		cwd: "/tmp",
		agent: { ...taskAgent, model: [opts.agentModel] },
		task: "test alias fallback",
		index: 0,
		id: opts.id,
		modelRegistry: makeRegistry(models, opts.missingAuthProviders ?? []),
		settings,
		enableLsp: false,
		parentActiveModelPattern: opts.parentActiveModelPattern,
		parentActiveProvider: opts.parentActiveProvider,
		...(opts.exactOnly
			? {
					perCallModelGrants: {
						settings,
						agentName: taskAgent.name,
						agentSource: "bundled" as const,
						agentModel: opts.agentModel,
					},
				}
			: {}),
	});
	return {
		exitCode: res.exitCode,
		stderr: res.stderr,
		pickedModel: captured.pickedModel,
		installedEntry: captured.installedEntry,
	};
}

describe("executor fallback, sidecar, ownership wait, and progress regressions", () => {
	describe("resolveSubagentRetryFallbackCandidates matches unfiltered alias resolution", () => {
		it("(a) role alias where first entry lacks credentials", async () => {
			const out = await runAliasCase({
				id: "alias-no-creds",
				agentModel: "@combo",
				roleDef: "anthropic/claude-sonnet-4-5,openai/gpt-4o",
				missingAuthProviders: ["anthropic"],
				parentActiveModelPattern: "openai/gpt-4o",
			});
			// authFallbackUsed is true so neither side installs a fallback chain; model falls back to openai/gpt-4o.
			expect(out.pickedModel).toBe("openai/gpt-4o");
			expect(out.installedEntry).toBeNull();
		});

		it("(b) role alias where first matching provider is disabled", async () => {
			const out = await runAliasCase({
				id: "alias-disabled",
				agentModel: "@combo",
				roleDef: "claude-sonnet-4-5",
				models: [sonnet(), proxySonnet(), gpt4o()],
				settingsPatch: { disabledProviders: ["anthropic"] },
				parentActiveModelPattern: "openai/gpt-4o",
			});
			// Baseline resolves @combo on unfiltered registry -> anthropic -> dropped by disabledProviders -> no chain.
			expect(out.pickedModel).toBe("proxy/claude-sonnet-4-5");
			expect(out.installedEntry).toBeNull();
		});

		it("(c) role alias where first matching provider is outside allowedProvider (offline mode)", async () => {
			const out = await runAliasCase({
				id: "alias-offline",
				agentModel: "@combo",
				roleDef: "claude-sonnet-4-5",
				models: [sonnet(), proxySonnet(), gpt4o()],
				settingsPatch: { "models.offline": true },
				parentActiveProvider: "proxy",
				parentActiveModelPattern: "openai/gpt-4o",
			});
			// Baseline resolves @combo on unfiltered registry -> anthropic -> filtered out by allowedProvider -> no chain.
			expect(out.pickedModel).toBe("proxy/claude-sonnet-4-5");
			expect(out.installedEntry).toBeNull();
		});

		it("(d) exactOnly on vs off matches candidate selection", async () => {
			const off = await runAliasCase({
				id: "alias-exact-off",
				agentModel: "@combo",
				roleDef: "anthropic/claude-sonnet-4-5",
				exactOnly: false,
				parentActiveModelPattern: "anthropic/claude-sonnet-4-5",
			});
			const on = await runAliasCase({
				id: "alias-exact-on",
				agentModel: "@combo",
				roleDef: "anthropic/claude-sonnet-4-5",
				exactOnly: true,
				parentActiveModelPattern: "anthropic/claude-sonnet-4-5",
			});
			expect(off.installedEntry).toEqual({
				primary: "anthropic/claude-sonnet-4-5",
				chain: ["openai/gpt-4o"],
			});
			expect(on.pickedModel).toBeNull();
			expect(on.installedEntry).toBeNull();
		});
	});

	it("unserializable structured yield data logs warning, drops stale sidecar, and keeps result", async () => {
		const artifactsDir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-sidecar-cycle-"));
		const sidecarPath = path.join(artifactsDir, "SidecarAgent.json");
		const warnSpy = vi.spyOn(logger, "warn").mockImplementation(() => {});
		try {
			await fs.writeFile(sidecarPath, '{"stale":true}\n');
			const circular: Record<string, unknown> = { label: "loop" };
			circular.self = circular;
			const fake = fakeSession({
				onPrompt: f => f.emit(yieldEnd(circular)),
			});
			vi.spyOn(sdkModule, "createAgentSession").mockResolvedValue(sessionResult(fake.session));

			const res = await runSubprocess({
				cwd: "/tmp",
				agent: taskAgent,
				task: "yield circular",
				index: 0,
				id: "SidecarAgent",
				artifactsDir,
				outputSchema: { type: "object", properties: { label: { type: "string" } } },
				modelRegistry: makeRegistry([sonnet()]),
				settings: Settings.isolated({ "task.maxRecursionDepth": 1 }),
				enableLsp: false,
			});

			expect(res.exitCode).toBe(0);
			expect(
				await fs.stat(sidecarPath).then(
					() => true,
					() => false,
				),
			).toBe(false);
			expect(
				warnSpy.mock.calls.some(([msg]) => msg === "Failed to persist subagent structured output sidecar"),
			).toBe(true);
		} finally {
			await fs.rm(artifactsDir, { recursive: true, force: true });
		}
	});

	it("runSubagentFollowUpTurn shares the 3 ownership waits across session replacements", async () => {
		const id = "OwnershipWaitAgent";
		const registry = AgentRegistry.global();
		let waitCalls = 0;
		const makeBusySession = (replaceOnSet: boolean): AgentSession => {
			let streaming = true;
			const s = {
				...createSessionDefaults(),
				state: { messages: [] },
				agent: { state: { systemPrompt: ["t"] } },
				model: undefined,
				extensionRunner: undefined,
				sessionManager: { appendSessionInit: () => {} },
				getActiveToolNames: () => ["read", "yield"],
				getEnabledToolNames: () => ["read", "yield"],
				getAllToolNames: () => ["read", "yield"],
				subscribe: () => () => {},
				prompt: async () => true,
				get isStreaming() {
					return streaming;
				},
				waitForIdle: async () => {
					waitCalls++;
					// Each session stays busy for 2 waits before going idle: 2+2 = 4 > shared cap 3.
					if (waitCalls % 2 === 0) streaming = false;
				},
				setWorkPoolYieldItems: async () => {
					if (replaceOnSet) {
						registry.detachSession(id);
						registry.attachSession(id, makeBusySession(false));
					}
				},
			} as unknown as AgentSession;
			return s;
		};
		const s1 = makeBusySession(true);
		registry.register({ id, displayName: id, kind: "sub", session: s1, status: "idle" });
		try {
			await expect(runSubagentFollowUpTurn({ id, agent: taskAgent, message: "follow up" })).rejects.toThrow(
				"stayed busy through 3 ownership waits",
			);
			expect(waitCalls).toBe(3);
		} finally {
			registry.unregister(id);
		}
	});

	it("empty text_delta still sets streaming state to text", async () => {
		const seen: Array<AgentProgress["streaming"]> = [];
		const fake = fakeSession({
			onPrompt: f => {
				f.emit({
					type: "message_update",
					message: { role: "assistant", content: [] },
					assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: "" },
				} as unknown as AgentSessionEvent);
				f.emit(yieldEnd());
			},
		});
		vi.spyOn(sdkModule, "createAgentSession").mockResolvedValue(sessionResult(fake.session));

		await runSubprocess({
			cwd: "/tmp",
			agent: taskAgent,
			task: "empty delta",
			index: 0,
			id: "EmptyDeltaAgent",
			modelRegistry: makeRegistry([sonnet()]),
			settings: Settings.isolated({ "task.maxRecursionDepth": 1 }),
			enableLsp: false,
			onProgress: p => seen.push(p.streaming),
		});

		expect(seen).toContainEqual({ kind: "text" });
	});

	it("TaskTool re-resolves policy after waiting on the spawn semaphore", async () => {
		const firstStarted = Promise.withResolvers<void>();
		const firstGate = Promise.withResolvers<void>();
		const secondQueued = Promise.withResolvers<void>();
		const origAcquire = Semaphore.prototype.acquire;
		let acquireCalls = 0;
		vi.spyOn(Semaphore.prototype, "acquire").mockImplementation(function (this: Semaphore, signal?: AbortSignal) {
			const acquired = origAcquire.call(this, signal);
			if (++acquireCalls === 2) secondQueued.resolve();
			return acquired;
		});
		const calls: string[] = [];
		const settings = Settings.isolated({
			"async.enabled": false,
			"task.batch": false,
			"task.maxConcurrency": 1,
			"task.maxRecursionDepth": 1,
			"task.disabledAgents": [],
		});
		let spawns = "*";
		const artifactsDir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-queued-policy-"));
		let seq = 0;
		const session = {
			...createSessionDefaults(),
			cwd: artifactsDir,
			settings,
			modelRegistry: makeRegistry([sonnet()]),
			getSessionFile: () => undefined,
			getSessionSpawns: () => spawns,
			getSessionAgents: () => [],
			getActiveModelString: () => "anthropic/claude-sonnet-4-5",
			getModelString: () => "anthropic/claude-sonnet-4-5",
			allocateOutputArtifact: async () => path.join(artifactsDir, `a-${++seq}.md`),
			allocateSubagentArtifact: async (id: string) => path.join(artifactsDir, `${id}.md`),
			getArtifactsDir: () => artifactsDir,
		} as unknown as ToolSession;
		const tool = TaskTool.withAgents(session, [taskAgent]);
		vi.spyOn(executorModule, "runSubprocess").mockImplementation(async opts => {
			const label = opts.task.includes("first") ? "first" : "second";
			calls.push(label);
			if (label === "first") {
				firstStarted.resolve();
				await firstGate.promise;
			}
			return {
				index: opts.index,
				id: opts.id ?? "t",
				agent: opts.agent.name,
				agentSource: opts.agent.source,
				task: opts.task,
				exitCode: 0,
				output: "ok",
				stderr: "",
				truncated: false,
				durationMs: 1,
				tokens: 0,
				requests: 1,
			};
		});
		try {
			const p1 = tool.execute("c1", { agent: "task", task: "first" });
			const started = await Promise.race([
				firstStarted.promise.then(() => "started" as const),
				p1.then(r => ({ early: r })),
			]);
			if (started !== "started") throw new Error(`c1 returned early: ${JSON.stringify(started.early)}`);
			const p2 = tool.execute("c2", { agent: "task", task: "second" });
			// Wait until c2 completes preflight and parks on the semaphore slot held by c1.
			await secondQueued.promise;
			spawns = "";
			firstGate.resolve();
			await p1;
			const r2 = await p2;
			expect(calls).toEqual(["first"]);
			expect(r2.content.map(c => (c.type === "text" ? c.text : "")).join("\n")).toContain("disabled");
		} finally {
			firstGate.resolve();
			await fs.rm(artifactsDir, { recursive: true, force: true });
		}
	});

	it("applyNestedPatches does not stage files if commitMessage throws", async () => {
		const root = await fs.mkdtemp(path.join(os.tmpdir(), "omp-nested-patch-"));
		const nested = path.join(root, "sub");
		await fs.mkdir(nested, { recursive: true });
		const git = async (...args: string[]) => {
			const proc = Bun.spawn(["git", ...args], {
				cwd: nested,
				stdout: "pipe",
				stderr: "pipe",
				env: {
					...process.env,
					GIT_AUTHOR_NAME: "Test",
					GIT_AUTHOR_EMAIL: "test@example.com",
					GIT_COMMITTER_NAME: "Test",
					GIT_COMMITTER_EMAIL: "test@example.com",
				},
			});
			const [stdout, stderr, code] = await Promise.all([
				new Response(proc.stdout).text(),
				new Response(proc.stderr).text(),
				proc.exited,
			]);
			if (code !== 0) throw new Error(`git ${args.join(" ")} failed: ${stderr}`);
			return stdout.trim();
		};
		try {
			await git("init", "-b", "main");
			await fs.writeFile(path.join(nested, "a.txt"), "hello\n");
			await git("add", "a.txt");
			await git("commit", "-m", "init");
			const patch = [
				"diff --git a/a.txt b/a.txt",
				"--- a/a.txt",
				"+++ b/a.txt",
				"@@ -1 +1 @@",
				"-hello",
				"+world",
				"",
			].join("\n");
			await expect(
				applyNestedPatches(root, [{ relativePath: "sub", patch }], async () => {
					throw new Error("commit-msg-boom");
				}),
			).rejects.toThrow("commit-msg-boom");
			expect(await git("diff", "--cached", "--name-only")).toBe("");
		} finally {
			await fs.rm(root, { recursive: true, force: true });
		}
	});

	it("falsy non-nullish message content and usage still fall back to event fields", async () => {
		const seenRecent: string[] = [];
		const fake = fakeSession({
			onPrompt: f => {
				f.emit({
					type: "message_update",
					message: { role: "assistant", content: "" },
					content: [{ type: "text", text: "fallback-update" }],
				} as unknown as AgentSessionEvent);
				f.emit({
					type: "message_end",
					message: { role: "assistant", content: "", usage: 0 },
					content: [{ type: "text", text: "fallback-end" }],
					usage: { input: 7, output: 3, cacheRead: 0, cacheWrite: 0, totalTokens: 10 },
				} as unknown as AgentSessionEvent);
				f.emit({ type: "agent_end", messages: [] } as unknown as AgentSessionEvent);
			},
		});
		vi.spyOn(sdkModule, "createAgentSession").mockResolvedValue(sessionResult(fake.session));

		const res = await runSubprocess({
			cwd: "/tmp",
			agent: taskAgent,
			task: "falsy fallback",
			index: 0,
			id: "FalsyFallbackAgent",
			modelRegistry: makeRegistry([sonnet()]),
			settings: Settings.isolated({ "task.maxRecursionDepth": 1 }),
			enableLsp: false,
			onProgress: p => {
				if (p.recentOutput) seenRecent.push(...p.recentOutput);
			},
		});

		expect(seenRecent.some(t => t.includes("fallback-update"))).toBe(true);
		expect(res.output).toContain("fallback-end");
		expect(res.usage?.totalTokens).toBe(10);
	});
});
