/** A session opened with `compaction` keeps a long turn inside the model's window; one opened without it runs as before (docs/core/engine.md). */
import { describe, expect, test } from "bun:test";
import { call, coreLines, type EngineProcess, type Frame, HOST_SEARCH, type Layout, makeLayout, modelSpec, say, textOf, toolResult, useHarness } from "./engine-process";
import type { ChatBody, ScriptedReply } from "./recorder";

const h = useHarness();
const SYSTEM = "You are the build helper.";
const WINDOW = 10_000;
const WIDER_THAN_THE_PROVIDERS = WINDOW * 3;
const NOTES = 14;
const SUMMARY = "SUMMARY: the helper is reading the build notes one by one.";
const tokensOf = (body: ChatBody): number => Math.ceil(JSON.stringify([body.messages, body.tools ?? []]).length / 4);
const note = (n: number): string => `note ${n}: ${"the build log line. ".repeat(180)}`;

type Kind = "lead" | "subagent" | "summary";
/** A subagent's system text is the session's, then its block. */
function kindOf(body: ChatBody): Kind {
	const system = body.messages.filter(m => m.role === "system" || m.role === "developer").map(m => textOf(m.content)).join("\n\n");
	return system === SYSTEM ? "lead" : system.startsWith(SYSTEM) ? "subagent" : "summary";
}

function counted(engine: EngineProcess) {
	const got = (kind: Kind) => h.recorder.chatBodies.filter(b => kindOf(b) === kind).length, usages = engine.framesOf("usage");
	return {
		requests: { lead: got("lead"), subagent: got("subagent"), summary: got("summary") },
		frames: {
			lead: usages.filter(f => !f.subagent && !f.compaction).length, subagent: usages.filter(f => f.subagent && !f.compaction).length,
			summary: usages.filter(f => f.compaction && !f.subagent).length,
		},
	};
}

interface Seen { tokens: number; kind: Kind; refused: boolean }
function windowedProvider(): Seen[] {
	const seen: Seen[] = [];
	let searched = 0;
	h.recorder.otherwise((body): ScriptedReply => {
		const promptTokens = tokensOf(body), kind = kindOf(body), refused = promptTokens > WINDOW;
		seen.push({ tokens: promptTokens, kind, refused });
		if (refused) {
			const message = `This model's maximum context length is ${WINDOW} tokens. However, your messages resulted in ${promptTokens} tokens.`;
			return { status: 400, body: JSON.stringify({ error: { message, type: "invalid_request_error", code: "context_length_exceeded" } }) };
		}
		if (kind === "summary") return { text: SUMMARY, promptTokens };
		return searched++ < NOTES ? { parts: [call("search", { query: `note ${searched}` })], promptTokens } : { text: "All notes are read.", promptTokens };
	});
	return seen;
}

const session = (layout: Layout, overrides: Record<string, unknown>, lines: readonly string[] = []) => h.open(layout, { tools: [HOST_SEARCH], ...overrides }, lines);
const windowOf = (context_window: number) => ({ models: [modelSpec(h.recorder, { context_window })] });

async function readNotes(engine: EngineProcess): Promise<Frame[]> {
	engine.send(say("Read every build note."));
	let n = 0;
	await engine.driveTurn({ onCall: f => toolResult(f.id, note(++n)) });
	return engine.framesOf("settled");
}
const searches = (engine: EngineProcess): unknown[] => engine.framesOf("tool_call").map(f => (f.arguments as { query: unknown }).query);
const EACH_NOTE_ONCE = Array.from({ length: NOTES }, (_, i) => `note ${i + 1}`);

describe("a task longer than the window of a provider that refuses a longer request", () => {
	test("a session that compacts finishes it with no request over the window, and its lines open the compacted session", async () => {
		const layout = await makeLayout(), seen = windowedProvider();
		const engine = await session(layout, { ...windowOf(WINDOW), compaction: true, request_ids: true });
		expect(await readNotes(engine)).toEqual([{ type: "settled", says: 1, outcome: "completed" }]);
		expect(seen.filter(s => s.refused)).toEqual([]);
		expect(Math.max(...seen.map(s => s.tokens))).toBeLessThanOrEqual(WINDOW);
		const { requests, frames } = counted(engine);
		expect(requests.lead).toBe(NOTES + 1);
		const compactions = coreLines(engine.seen).filter(line => JSON.parse(line).type === "compaction").length;
		expect(compactions).toBeGreaterThan(0);
		expect(requests.summary).toBeGreaterThan(compactions);
		expect(frames).toEqual(requests);
		const asked = h.recorder.requests.filter(r => r.url.endsWith("/chat/completions"));
		expect(asked.filter(r => r.by === "summary")).toHaveLength(requests.summary);
		expect(engine.framesOf("usage").map(f => f.request).sort()).toEqual(asked.map(r => r.id).sort());
		expect(searches(engine)).toEqual(EACH_NOTE_ONCE);
		expect(engine.framesOf("usage").filter(f => f.failed)).toEqual([]);

		const lines = coreLines(engine.seen);
		engine.kill();
		await engine.exited;
		h.recorder.reset();
		h.recorder.script({ text: "They are build logs." });
		const again = await session(layout, { ...windowOf(WINDOW), compaction: true }, lines);
		again.send(say("What did the notes say?"));
		expect((await again.untilSettled()).outcome).toBe("completed");
		const reopened = JSON.stringify(h.recorder.chatBodies[0]!.messages);
		expect(reopened).toContain(SUMMARY);
		expect(reopened).toContain(`note ${NOTES}:`);
		expect(reopened).not.toContain("note 1:");
		expect(tokensOf(h.recorder.chatBodies[0]!)).toBeLessThanOrEqual(WINDOW);
	}, 180_000);

	test("a request the provider refuses as too long is compacted and sent again in the same turn", async () => {
		const seen = windowedProvider();
		const engine = await session(await makeLayout(), { ...windowOf(WIDER_THAN_THE_PROVIDERS), compaction: true });
		expect(await readNotes(engine)).toEqual([{ type: "settled", says: 1, outcome: "completed" }]);
		const refused = seen.filter(s => s.refused).length;
		expect(refused).toBeGreaterThan(0);
		seen.forEach((s, i) => { if (s.refused) expect(seen[i + 1]?.kind).toBe("summary"); });
		const { requests, frames } = counted(engine);
		expect(requests.lead).toBe(NOTES + 1 + refused);
		expect(frames).toEqual(requests);
		expect(searches(engine)).toEqual(EACH_NOTE_ONCE);
		expect(engine.framesOf("usage").filter(f => f.failed)).toHaveLength(refused);
		expect(h.recorder.chatBodies.at(-1)!.messages.filter(m => m.role === "tool").length).toBeLessThan(NOTES);
	}, 180_000);

	test.each([["without compaction", {}], ["with compaction false", { compaction: false }]])("a session opened %s sends each longer request until the refusal fails its turn", async (_name, option) => {
		const seen = windowedProvider();
		const engine = await session(await makeLayout(), { ...windowOf(WINDOW), ...option });
		expect(await readNotes(engine)).toMatchObject([{ outcome: "failed", error: { status: 400 } }]);
		expect(seen.map(s => s.kind)).toEqual(seen.map(() => "lead"));
		expect(seen.map(s => s.refused)).toEqual([...seen.slice(1).map(() => false), true]);
		seen.slice(1).forEach((s, i) => expect(s.tokens).toBeGreaterThan(seen[i]!.tokens));
		expect(h.recorder.chatBodies.at(-1)!.messages.filter(m => m.role === "tool")).toHaveLength(seen.length - 1);
		expect(counted(engine).frames).toEqual({ lead: seen.length, subagent: 0, summary: 0 });
	}, 180_000);

	test("a held turn asks for no summary, and the reopened session compacts when it runs on", async () => {
		const seen = windowedProvider();
		const first = await session(await makeLayout(), { ...windowOf(WINDOW), compaction: true });
		await readNotes(first);
		const compactionRound = seen.findIndex(s => s.kind === "summary");
		expect(compactionRound).toBeGreaterThan(0);
		first.kill();
		await first.exited;
		h.recorder.reset();

		const layout = await makeLayout(), heldSeen = windowedProvider();
		const engine = await session(layout, { ...windowOf(WINDOW), compaction: true, session: "conversation-2" });
		engine.send(say("Read every build note."));
		for (let n = 1; ; n++) {
			const tc = await engine.nextOfType("tool_call");
			if (n === compactionRound) engine.send({ type: "hold" });
			engine.send(toolResult(tc.id, note(n)));
			if (n === compactionRound) break;
		}
		const held = await engine.nextOfType("held");
		expect(heldSeen.map(s => s.kind)).toEqual(heldSeen.map(() => "lead"));
		expect(heldSeen).toHaveLength(compactionRound);

		const lines = coreLines(engine.seen.slice(0, engine.seen.indexOf(held)));
		engine.kill();
		await engine.exited;
		h.recorder.reset();
		const againSeen = windowedProvider();
		const again = await session(layout, { ...windowOf(WINDOW), compaction: true, session: "conversation-2" }, lines);
		again.send({ type: "retry" });
		let n = compactionRound;
		const { settled } = await again.driveTurn({ onCall: f => toolResult(f.id, note(++n)) });
		expect(settled.outcome).toBe("completed");
		expect(againSeen.some(s => s.kind === "summary")).toBe(true);
		expect(againSeen.filter(s => s.refused)).toEqual([]);
	}, 180_000);

	test("a subagent of a session that compacts outgrows the window and is not summarised", async () => {
		const reads = NOTES, subagentTokens: number[] = [];
		h.recorder.otherwise(body => {
			const promptTokens = tokensOf(body), kind = kindOf(body), results = body.messages.filter(m => m.role === "tool").length;
			if (kind === "summary") return { text: SUMMARY, promptTokens };
			if (kind === "subagent") {
				subagentTokens.push(promptTokens);
				return results < reads ? { parts: [call("search", { query: `note ${results}` })], promptTokens } : { text: "Looked.", promptTokens };
			}
			const tasks = [{ task: "Look A.", solutionSpace: "one look", name: "A" }];
			return results === 0 ? { parts: [call("task", { context: "Check the build.", tasks })], promptTokens } : { text: "Done.", promptTokens };
		});
		const engine = await session(await makeLayout(), { ...windowOf(WINDOW), compaction: true });
		expect(await readNotes(engine)).toEqual([{ type: "settled", says: 1, outcome: "completed" }]);
		expect(Math.max(...subagentTokens)).toBeGreaterThan(WINDOW);
		const { requests, frames } = counted(engine);
		expect(requests).toEqual({ lead: 2, subagent: reads + 1, summary: 0 });
		expect(frames).toEqual(requests);
	}, 180_000);
});
