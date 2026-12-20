import { describe, expect, it, vi } from "bun:test";
import { scheduler } from "node:timers/promises";
import { CompactionCancelledError } from "@lina-agent-runtime/agent-core";
import { withTimeout } from "@lina-agent-runtime/utils";
import { Settings } from "../src/config/settings";
import { type AsyncResultEntry, buildAsyncResultBatchMessage } from "../src/session/async-job-delivery";
import { cfgCompactionAutoContinue } from "../src/session/context-settings";
import { convertToLlm, USER_INTERRUPT_LABEL } from "../src/session/messages";
import { SessionMaintenance } from "../src/session/session-maintenance";
import { SessionManager } from "../src/session/session-manager";
import type { ToolSession } from "../src/tools";
import {
	assistantMessage,
	compactionResult,
	inlineExtensionRunner,
	useSessionHarness,
	userMessage,
} from "./helpers/agent-session-8";

async function cancellationFrom(promise: Promise<unknown>): Promise<CompactionCancelledError> {
	try {
		await promise;
	} catch (error) {
		if (error instanceof CompactionCancelledError) return error;
		throw error;
	}
	throw new Error("Expected compaction cancellation");
}

describe("AgentSession compaction cancellation source", () => {
	const experimental = false;
	const harness = useSessionHarness();

	/** Two-turn session; its compaction hook vetoes or answers "compacted" (gated: resolves `started`, awaits `release`). */
	async function createSession(hook: "veto" | "gated" | "pass" = "pass") {
		vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("Network access is forbidden"));
		const started = Promise.withResolvers<void>();
		const gate = Promise.withResolvers<void>();
		if (hook !== "gated") gate.resolve();
		const sessionManager = SessionManager.inMemory(harness.cwd);
		const usage = { ...assistantMessage().usage, input: 1_000, output: 100, totalTokens: 1_100 };
		sessionManager.appendMessage(userMessage("first turn"));
		sessionManager.appendMessage(assistantMessage("first answer", { usage }));
		sessionManager.appendMessage(userMessage("second turn"));
		const extensionRunner = await inlineExtensionRunner(harness, sessionManager, pi => {
			pi.on("session_before_compact", async event => {
				if (hook === "veto") return { cancel: true };
				started.resolve();
				await gate.promise;
				return { compaction: compactionResult(event.preparation) };
			});
		});
		const settings = {
			"compaction.keepRecentTokens": 1,
			"compaction.experimentalContextManagement": experimental,
		};
		const toolSession: ToolSession = {
			cwd: harness.cwd,
			hasUI: false,
			settings: Settings.isolated(settings),
			sessionManager,
			getSessionId: () => sessionManager.getSessionId(),
			getSessionFile: () => null,
			getSessionSpawns: () => null,
		};
		void toolSession;
		const tools = [] as const;
		const { session, mock } = harness.create({
			mock: { responses: [{ content: ["result acknowledged"] }] },
			sessionManager,
			settings,
			tools: [...tools],
			agent: { convertToLlm },
			config: { extensionRunner, builtInToolNames: [] },
		});
		return { session, mock, started: started.promise, release: gate.resolve };
	}

	it("leaves extension vetoes unmarked as user interrupts", async () => {
		const { session } = await createSession("veto");
		expect((await cancellationFrom(session.compact())).cause).toBeUndefined();
	});

	it("waits for manual compaction cleanup before starting a replacement prompt", async () => {
		const { session, started, release } = await createSession("gated");
		const cancellation = cancellationFrom(session.compact());
		await started;
		const prompt = vi.spyOn(session, "prompt").mockResolvedValue(true);
		const abortAndPrompt = session
			.abort({ reason: USER_INTERRUPT_LABEL })
			.then(() => session.prompt("replacement prompt"));

		await Promise.resolve();
		expect(prompt).not.toHaveBeenCalled();
		expect(session.isCompacting).toBe(true);

		release();
		await abortAndPrompt;
		expect(session.isCompacting).toBe(false);
		expect(prompt).toHaveBeenCalledWith("replacement prompt");
		expect((await cancellation).cause).toBe(USER_INTERRUPT_LABEL);
	});

	it("blocks an ordinary prompt until manual compaction cleanup resolves", async () => {
		const { session, started, release } = await createSession("gated");
		// The turn dispatch seam: prompt() must not reach it while compaction holds the agent subscription.
		const agentPrompt = vi.spyOn(session.agent, "prompt").mockImplementation(async () => {});
		const compaction = session.compact();
		await started;
		const promptPromise = session.prompt("normal prompt");

		await Promise.resolve();
		await Promise.resolve();
		expect(session.isCompacting).toBe(true);
		expect(agentPrompt).not.toHaveBeenCalled();

		release();
		await compaction;
		await promptPromise;
		expect(agentPrompt).toHaveBeenCalledTimes(1);
	});

	if (!experimental) {
		it("delivers an idle async result after manual compaction on the persisted compacted context", async () => {
			const { session, mock, started, release } = await createSession("gated");
			session.yieldQueue.register<AsyncResultEntry>("async-result-repro", { build: buildAsyncResultBatchMessage });
			const originalWait = SessionMaintenance.prototype.waitForContextReplacement;
			const flushStarted = Promise.withResolvers<void>();
			vi.spyOn(SessionMaintenance.prototype, "waitForContextReplacement").mockImplementation(function (
				this: SessionMaintenance,
			) {
				flushStarted.resolve();
				return originalWait.call(this);
			});

			const compaction = session.compact();
			await started;
			const receipt = session.yieldQueue.enqueueWithReceipt<AsyncResultEntry>("async-result-repro", {
				jobId: "job-during-compact",
				result: "JOB_DELIVERY_MARKER",
				job: undefined,
				durationMs: 0,
				epoch: 0,
			});
			try {
				await withTimeout(flushStarted.promise, 2_000, "Idle flush did not reach the compaction barrier");
				await scheduler.yield();
				expect(mock.calls).toHaveLength(0);
			} finally {
				release();
				await compaction;
			}
			await withTimeout(receipt, 2_000, "Async result was not delivered after compaction");
			await session.waitForIdle();
			expect(session.sessionManager.getBranch()).toContainEqual(
				expect.objectContaining({
					type: "custom_message",
					customType: "async-result",
					content: expect.stringContaining("JOB_DELIVERY_MARKER"),
				}),
			);
			expect(mock.calls).toHaveLength(1);
			const request = JSON.stringify(mock.calls[0]?.context);
			expect(request).toContain("compacted");
			expect(request).not.toContain("first turn");
			expect(request).toContain("JOB_DELIVERY_MARKER");
		});
	}

	it("resumes the interrupted turn when compaction rejects after the entry is appended", async () => {
		// Post-append bookkeeping throws, but the entry is committed: the turn the abort cut must still resume.
		const { session } = await createSession();
		cfgCompactionAutoContinue.override(session.settings, true);
		session.agent.state.isStreaming = true;
		vi.spyOn(session, "abort").mockImplementation(async () => {
			session.agent.state.isStreaming = false;
		});
		vi.spyOn(session.agent, "replaceMessages").mockImplementationOnce(() => {
			throw new Error("post-append bookkeeping failed");
		});
		const agentPrompt = vi.spyOn(session.agent, "prompt").mockImplementation(async () => {});

		await expect(session.compact()).rejects.toThrow("post-append bookkeeping failed");
		expect(session.sessionManager.getEntries().filter(entry => entry.type === "compaction")).toHaveLength(1);
		await session.waitForIdle();
		expect(agentPrompt).toHaveBeenCalledTimes(1);
		expect([agentPrompt.mock.calls[0]?.[0]].flat()).toContainEqual(
			expect.objectContaining({ role: "developer", synthetic: true }),
		);
	});
});
