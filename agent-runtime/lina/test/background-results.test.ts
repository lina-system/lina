/** Background result boundary delivery, idle coalescing, timestamps, and detached task handoff (lina#1999). */
import { describe, expect, test } from "bun:test";
import {
	buildAsyncResultBatchMessage,
	type AsyncResultEntry,
} from "../../packages/coding-agent/src/session/async-job-delivery";
import { YieldQueue } from "../../packages/coding-agent/src/session/yield-queue";
import { call, type Frame, HOST_SEARCH, makeLayout, say, textOf, toolResult, useHarness } from "./engine-process";

const h = useHarness();
const search = call("search", { query: "status" });

describe("core-owned detached background results in host", () => {
	test("delivers at next tool boundary after current tool results, never mid-generation, with timestamps", async () => {
		const engine = await h.open(await makeLayout(), { tools: [HOST_SEARCH], async_jobs: true });
		const observedAt = Date.now() - 500;
		const queuedAt = observedAt + 100;
		const jobId = "11111111-1111-4111-8111-111111111111";
		h.recorder.script(search, { text: "Combined answer." });

		engine.send(say("check status"));
		const tc = await engine.nextOfType("tool_call");
		// Result arrives while the tool call is still in flight, before its tool_result.
		engine.send({
			type: "background_result",
			items: [
				{
					id: jobId,
					label: "Compare A vs B",
					status: "completed",
					text: "A uses less memory than B.",
					observed_at: observedAt,
					queued_at: queuedAt,
				},
			],
		});
		// Current tool result finishes first; background result waits for the tool boundary after it.
		engine.send(toolResult(tc.id, "Current status: green."));
		const delivered = await engine.nextOfType("background_delivered");
		const settled = await engine.untilSettled();
		expect(settled.outcome).toBe("completed");
		expect(delivered.ids).toEqual([jobId]);
		expect(typeof delivered.delivered_at).toBe("number");
		expect(delivered.delivered_at as number).toBeGreaterThanOrEqual(queuedAt);
		expect(queuedAt).toBeGreaterThanOrEqual(observedAt);

		// First model request saw only the user turn; second saw toolResult BEFORE background finding.
		expect(h.recorder.chatBodies).toHaveLength(2);
		const second = h.recorder.chatBodies[1]!.messages;
		const toolIdx = second.findIndex(m => m.role === "tool" && textOf(m.content).includes("Current status: green."));
		const bgIdx = second.findIndex(m => textOf(m.content).includes("A uses less memory than B."));
		expect(toolIdx).toBeGreaterThan(-1);
		expect(bgIdx).toBeGreaterThan(toolIdx);
		// Internal job ID and timestamps must not leak into the message body.
		expect(textOf(second[bgIdx]!.content)).not.toContain(jobId);
		expect(textOf(second[bgIdx]!.content)).not.toContain(String(observedAt));
		expect(textOf(second[bgIdx]!.content)).not.toContain(String(queuedAt));
	}, 90_000);

	test("does not acknowledge background_result if turn stops before tool boundary or arrives while idle", async () => {
		const engine = await h.open(await makeLayout(), { tools: [HOST_SEARCH], async_jobs: true });
		const now = Date.now();
		// Arriving while idle must not start an untracked turn or send background_delivered.
		engine.send({
			type: "background_result",
			items: [
				{
					id: "22222222-2222-4222-8222-222222222222",
					label: "Idle check",
					status: "completed",
					text: "Should stay queued.",
					observed_at: now - 10,
					queued_at: now,
				},
			],
		});
		await Bun.sleep(200);
		expect(engine.framesOf("background_delivered")).toEqual([]);
		expect(h.recorder.chatBodies).toHaveLength(0);

		// Arriving during a turn that stops before reaching the tool boundary must stay unacknowledged.
		h.recorder.script(search, { text: "Never reached." });
		engine.send(say("start"));
		await engine.nextOfType("tool_call");
		engine.send({
			type: "background_result",
			items: [
				{
					id: "33333333-3333-4333-8333-333333333333",
					label: "Stopped check",
					status: "completed",
					text: "Must remain undelivered.",
					observed_at: now - 10,
					queued_at: now,
				},
			],
		});
		engine.send({ type: "stop" });
		expect((await engine.untilSettled()).outcome).toBe("stopped");
		await Bun.sleep(100);
		expect(engine.framesOf("background_delivered")).toEqual([]);
	}, 90_000);

	test("task with detach: true hands off via detach_task with agent_prompt without blocking or exposing internal task log", async () => {
		const engine = await h.open(await makeLayout(), {
			tools: [HOST_SEARCH],
			async_jobs: true,
			agents: [{ name: "scout", description: "Read-only scout", prompt: "Stay concise and cite sources." }],
		});
		h.recorder.script(
			call("task", {
				context: "Short comparison.",
				detach: true,
				tasks: [{ name: "Compare", agent: "scout", task: "Compare option A and B.", solutionSpace: "read-only" }],
			}),
			{ text: "Checking that in the background." },
			{ text: "Second answer." },
		);
		engine.send(say("compare A and B"));
		const ask = await engine.nextOfType("ask");
		expect(ask.tool).toBe("task");
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		const detach = await engine.nextOfType("detach_task");
		expect(detach.label).toBe("Compare");
		expect(detach.task).toContain("Compare option A and B.");
		expect(detach.agent_prompt).toBe("Stay concise and cite sources.");
		engine.send({
			type: "detach_accepted",
			id: detach.id,
			job_id: "44444444-4444-4444-8444-444444444444",
		});
		const settled = await engine.untilSettled();
		expect(settled.outcome).toBe("completed");
		const toolReply = textOf(h.recorder.chatBodies[1]!.messages.find(m => m.role === "tool")!.content);
		expect(toolReply).not.toContain("agent://");
		expect(toolReply).not.toContain("proc://");
		expect(toolReply).not.toContain("44444444-4444-4444-8444-444444444444");

		// Conversation stays responsive and accepts the next message immediately.
		engine.send(say("meanwhile, quick question"));
		expect((await engine.untilSettled()).outcome).toBe("completed");
		expect(h.recorder.chatBodies).toHaveLength(3);
	}, 90_000);

	test("task without detach stays inline and never emits detach_task", async () => {
		const engine = await h.open(await makeLayout(), { tools: [HOST_SEARCH], async_jobs: true });
		h.recorder.script(
			call("task", {
				context: "Inline check.",
				tasks: [{ name: "Inline", task: "Do inline work.", solutionSpace: "read-only" }],
			}),
			{ text: "Inline child done." },
			{ text: "Parent done." },
		);
		engine.send(say("run inline task"));
		const ask = await engine.nextOfType("ask");
		expect(ask.tool).toBe("task");
		engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		const settled = await engine.untilSettled();
		expect(settled.outcome).toBe("completed");
		expect(engine.framesOf("detach_task")).toEqual([]);
	}, 90_000);
});

describe("in-process async-result queue timestamps and idle batching", () => {
	test("several idle results cause one wake and record observedAt, queuedAt, and deliveredAt", async () => {
		const wakes: Array<unknown[]> = [];
		let flush: (() => Promise<void>) | undefined;
		const queue = new YieldQueue({
			isStreaming: () => false,
			injectIdle: async messages => {
				wakes.push(messages);
			},
			scheduleIdleFlush: run => {
				flush = run;
			},
		});
		queue.register<AsyncResultEntry>("async-result", {
			build: buildAsyncResultBatchMessage,
		});
		const t0 = Date.now() - 200;
		const p1 = queue.enqueueWithReceipt<AsyncResultEntry>("async-result", {
			jobId: "j1",
			result: "first",
			job: undefined,
			durationMs: 10,
			epoch: 0,
			observedAt: t0,
			queuedAt: t0 + 20,
		});
		const p2 = queue.enqueueWithReceipt<AsyncResultEntry>("async-result", {
			jobId: "j2",
			result: "second",
			job: undefined,
			durationMs: 15,
			epoch: 0,
			observedAt: t0 + 5,
			queuedAt: t0 + 25,
		});
		expect(flush).toBeDefined();
		await flush!();
		await Promise.all([p1, p2]);
		expect(wakes).toHaveLength(1);
		const msg = wakes[0]![0] as Frame & {
			details: { jobs: Array<{ jobId: string; observedAt: number; queuedAt: number; deliveredAt: number }> };
		};
		expect(msg.details.jobs).toHaveLength(2);
		for (const job of msg.details.jobs) {
			expect(job.observedAt).toBeLessThanOrEqual(job.queuedAt);
			expect(job.queuedAt).toBeLessThanOrEqual(job.deliveredAt);
		}
	});
});
