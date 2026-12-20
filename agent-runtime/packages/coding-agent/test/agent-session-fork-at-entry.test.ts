import { afterEach, beforeEach, describe, expect, it, vi } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { Agent } from "@lina-agent-runtime/agent-core";
import { createMockModel } from "@lina-agent-runtime/ai/providers/mock";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { ModelRegistry } from "@lina-agent-runtime/coding-agent/config/model-registry";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import type { ExtensionRunner } from "@lina-agent-runtime/coding-agent/extensibility/extensions";
import { AgentSession, SessionBusyError } from "@lina-agent-runtime/coding-agent/session/agent-session";
import { AuthStorage } from "@lina-agent-runtime/coding-agent/session/auth-storage";
import { SessionManager } from "@lina-agent-runtime/coding-agent/session/session-manager";
import { removeWithRetries, spillUrl } from "@lina-agent-runtime/utils";
import { assistantMsg } from "./utilities";

describe("AgentSession.fork(entryId)", () => {
	let tempDir: string;
	let session: AgentSession | undefined;
	let authStorage: AuthStorage | undefined;
	/** Resolves once a prompt reaches the model, which then streams for a minute. */
	let providerStarted: PromiseWithResolvers<void>;

	beforeEach(async () => {
		tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-fork-at-entry-"));
		providerStarted = Promise.withResolvers<void>();
	});

	afterEach(async () => {
		if (session) session.agent.state.isStreaming = false;
		await session?.dispose();
		session = undefined;
		authStorage?.close();
		await removeWithRetries(tempDir);
		vi.restoreAllMocks();
	});

	/** A persisted session seeded with [user, assistant(spill URL), user, assistant]; returns the assistant entry to fork at. */
	async function createSeededSession(extensionRunner?: ExtensionRunner) {
		const agent = new Agent({
			getApiKey: () => "test-key",
			initialState: { model: getBundledModel("anthropic", "claude-sonnet-4-5")!, systemPrompt: ["Test"], tools: [] },
			streamFn: createMockModel({
				handler: () => {
					providerStarted.resolve();
					return { content: ["slow reply"], delayMs: 60_000 };
				},
			}).stream,
		});
		authStorage = await AuthStorage.create(":memory:");
		authStorage.keys.setRuntime("anthropic", "test-key");
		session = new AgentSession({
			agent,
			sessionManager: SessionManager.create(tempDir, path.join(tempDir, "sessions")),
			settings: Settings.isolated({ "compaction.enabled": false }),
			modelRegistry: new ModelRegistry(authStorage, path.join(tempDir, "models.yml")),
			extensionRunner,
		});
		const manager = session.sessionManager;
		const artifactId = await manager.saveArtifact("kept tool output");
		if (artifactId === undefined) throw new Error("Expected a persisted artifact");
		manager.appendMessage({ role: "user", content: "first", timestamp: Date.now() });
		const forkAt = manager.appendMessage(assistantMsg(`Full output: ${spillUrl(artifactId)}`));
		manager.appendMessage({ role: "user", content: "second", timestamp: Date.now() });
		manager.appendMessage(assistantMsg("second reply"));
		session.agent.replaceMessages(manager.buildSessionContext().messages);
		await manager.flush();
		return { session, artifactId, forkAt };
	}

	/** Marks `target` as busy mid-transition, releasing when `controller` aborts it. */
	function startUserWork(target: AgentSession, controller: AbortController): void {
		target.agent.state.isStreaming = true;
		controller.signal.addEventListener(
			"abort",
			() => {
				target.agent.state.isStreaming = false;
			},
			{ once: true },
		);
	}

	function branchHook(emit: (event: { type: string }) => Promise<unknown>): ExtensionRunner {
		return {
			hasHandlers: (eventType: string) => eventType === "session_before_branch",
			emit,
		} as unknown as ExtensionRunner;
	}

	/** The fork left `sourceFile` as the session's only transcript. */
	async function expectNoNewSessionFile(target: AgentSession, sourceFile: string): Promise<void> {
		expect(target.sessionFile).toBe(sourceFile);
		const transcripts = (await fs.readdir(path.dirname(sourceFile))).filter(name => name.endsWith(".jsonl"));
		expect(transcripts).toEqual([path.basename(sourceFile)]);
	}

	it("keeps cited artifacts resolvable and allocates fresh ids after the cut", async () => {
		const { session, artifactId, forkAt } = await createSeededSession();
		const sourceFile = session.sessionFile;

		expect(await session.fork(forkAt)).toBe(true);

		expect(session.sessionFile).not.toBe(sourceFile);
		const keptPath = await session.sessionManager.getArtifactPath(artifactId);
		expect(await Bun.file(keptPath!).text()).toBe("kept tool output");
		expect(await session.sessionManager.saveArtifact("fork output")).not.toBe(artifactId);
		expect(await Bun.file(keptPath!).text()).toBe("kept tool output");
	});

	it("leaves the session file and live messages untouched when session_before_branch vetoes", async () => {
		const emit = vi.fn(async (event: { type: string }) =>
			event.type === "session_before_branch" ? { cancel: true } : undefined,
		);
		const { session, forkAt } = await createSeededSession(branchHook(emit));
		const sourceFile = session.sessionFile!;
		const sourceRaw = await Bun.file(sourceFile).text();
		const sourceMessages = structuredClone(session.messages);

		expect(await session.fork(forkAt)).toBe(false);

		expect(emit).toHaveBeenCalledWith({ type: "session_before_branch", reason: "fork", entryId: forkAt });
		expect(session.messages).toEqual(sourceMessages);
		expect(await Bun.file(sourceFile).text()).toBe(sourceRaw);
		await expectNoNewSessionFile(session, sourceFile);
	});

	it("refuses while a turn is streaming and keeps the session in place", async () => {
		const { session, forkAt } = await createSeededSession();
		const sourceFile = session.sessionFile;
		const turn = session.prompt("third");
		await providerStarted.promise;

		await expect(session.fork(forkAt)).rejects.toBeInstanceOf(SessionBusyError);
		expect(session.sessionFile).toBe(sourceFile);

		await session.abort({ goalReason: "internal", reason: "test cleanup" });
		await turn;
	});

	it("refuses when user work starts while session_before_branch awaits", async () => {
		const userWork = new AbortController();
		const { session: seeded, forkAt } = await createSeededSession(
			branchHook(async () => startUserWork(session!, userWork)),
		);
		const sourceFile = seeded.sessionFile!;
		expect(seeded.isBusyForSnapshot).toBe(false);

		try {
			await expect(seeded.fork(forkAt)).rejects.toBeInstanceOf(SessionBusyError);
			await expectNoNewSessionFile(seeded, sourceFile);
		} finally {
			userWork.abort();
		}
	});

	it.each([
		["an entry fork", false],
		["a whole-session fork that requires idle", true],
	])(
		"refuses %s when user work starts while the pre-cut flush awaits, keeping the old session's state",
		async (_label, wholeSession) => {
			const { session: seeded, forkAt } = await createSeededSession();
			const sourceFile = seeded.sessionFile!;
			// A running auto-learn capture is old-session state the transition would abort.
			const capture = Promise.withResolvers<void>();
			let captureSignal: AbortSignal | undefined;
			const captureRun = seeded.runAutolearnCapture(async signal => {
				captureSignal = signal;
				await capture.promise;
			});
			const userWork = new AbortController();
			const flush = seeded.sessionManager.flush.bind(seeded.sessionManager);
			vi.spyOn(seeded.sessionManager, "flush").mockImplementation(async () => {
				startUserWork(seeded, userWork);
				await flush();
			});
			expect(seeded.isBusyForSnapshot).toBe(false);

			const fork = wholeSession ? seeded.fork(undefined, { requireIdle: true }) : seeded.fork(forkAt);
			try {
				await expect(fork).rejects.toBeInstanceOf(SessionBusyError);
				expect(captureSignal?.aborted).toBe(false);
				await expectNoNewSessionFile(seeded, sourceFile);
			} finally {
				userWork.abort();
				capture.resolve();
				await captureRun;
			}
		},
	);

	it.each([
		["the assistant tool-call message", "batch"],
		["a mid-batch tool result", "firstResult"],
	] as const)("extends a cut at %s through the batch's recorded results", async (_label, cutAt) => {
		const emit = vi.fn(async (_event: { type: string }) => undefined);
		const { session } = await createSeededSession(branchHook(emit));
		const manager = session.sessionManager;
		const toolResult = (toolCallId: string) => ({
			role: "toolResult" as const,
			toolCallId,
			toolName: "read",
			content: [{ type: "text" as const, text: `result ${toolCallId}` }],
			isError: false,
			timestamp: Date.now(),
		});
		const ids = {
			batch: manager.appendMessage({
				...assistantMsg("reading"),
				content: [
					{ type: "toolCall", id: "call-a", name: "read", arguments: { path: "a" } },
					{ type: "toolCall", id: "call-b", name: "read", arguments: { path: "b" } },
				],
				stopReason: "toolUse",
			}),
			firstResult: manager.appendMessage(toolResult("call-a")),
		};
		// A label between results is a non-message entry the cut steps over.
		manager.appendLabelChange(ids.firstResult, "checked");
		const lastResult = manager.appendMessage(toolResult("call-b"));
		manager.appendMessage({ role: "user", content: "after the batch", timestamp: Date.now() });
		session.agent.replaceMessages(manager.buildSessionContext().messages);

		expect(await session.fork(ids[cutAt])).toBe(true);

		const kept = session.sessionManager.getBranch().filter(entry => entry.type === "message");
		expect(kept.at(-1)?.id).toBe(lastResult);
		expect(session.messages.at(-1)).toMatchObject({ role: "toolResult", toolCallId: "call-b" });
		expect(emit).toHaveBeenCalledWith({ type: "session_before_branch", reason: "fork", entryId: lastResult });
	});
});
