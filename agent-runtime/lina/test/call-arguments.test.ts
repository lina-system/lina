/** What a model writes in its tool calls is kept masked in the session's lines and in every later request, and runs as written. */
import { expect, test } from "bun:test";
import { coreLines, type EngineProcess, type Frame, HOST_SEARCH, makeLayout, say, textOf, toolResult, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const FIND = {
	...HOST_SEARCH,
	parameters: {
		type: "object",
		properties: {
			query: { type: "string" },
			limit: { type: "number" },
			exact: { type: "boolean" },
			after: { type: ["string", "null"] },
			tags: { type: "array", items: { type: ["string", "number"] } },
			scope: { type: "object", properties: { folder: { type: "string" } } },
		},
		required: ["query"],
	},
};
const WRITTEN = { query: "notes RAW-QUERY", limit: 3, exact: true, after: null, tags: ["RAW-TAG", 7], scope: { folder: "plain folder" } };
const KEPT = { query: "notes MASKED-QUERY", limit: 3, exact: true, after: null, tags: ["MASKED-TAG", 7], scope: { folder: "plain folder" } };
// A command whose output tells which text it ran with: `RAW-X` has 5 bytes, `MASKED-X` 8.
const COUNT = { command: "printf %s RAW-X | wc -c" };

const maskRaw = (engine: EngineProcess) => { engine.masks = texts => texts.map(t => t.replaceAll("RAW", "MASKED")); };
const callsIn = (body: ChatBody) =>
	body.messages.filter(m => m.role === "assistant")
		.flatMap(m => (m.tool_calls as Array<{ function: { arguments: string } }> | undefined) ?? [])
		.map(c => JSON.parse(c.function.arguments) as Record<string, unknown>);
const callsInLines = (lines: readonly string[]) =>
	lines.map(line => JSON.parse(line)).filter(l => l.type === "message" && l.message?.role === "assistant")
		.flatMap(l => l.message.content).filter((p: { type: string }) => p.type === "toolCall")
		.map((p: { arguments: Record<string, unknown> }) => p.arguments);

test("a call's arguments are masked in the session's lines and the next request, and its tools run with them as written", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, { tools: [FIND] });
	maskRaw(engine);
	h.recorder.script(
		{ parts: [{ toolCall: { name: "search", arguments: WRITTEN } }, { toolCall: { name: "bash", arguments: COUNT } }] },
		{ text: "Done." },
	);
	engine.send(say("Find the notes."));
	const { calls, settled } = await engine.driveTurn({ onCall: (f: Frame) => toolResult(f.id, "Found it.") });
	expect(settled.outcome).toBe("completed");

	expect(calls.map(f => f.arguments)).toEqual([WRITTEN]);
	const lines = coreLines(engine.seen);
	expect(callsInLines(lines)).toEqual([KEPT, { command: "printf %s MASKED-X | wc -c" }]);
	expect(lines.join("\n")).not.toContain("RAW-");

	const next = h.recorder.chatBodies[1]!;
	expect(callsIn(next)).toEqual([KEPT, { command: "printf %s MASKED-X | wc -c" }]);
	const counted = textOf(next.messages.filter(m => m.role === "tool").at(-1)?.content);
	expect(counted).toMatch(/\b5\b/);
	expect(counted).not.toMatch(/\b8\b/);
	expect(JSON.stringify(next)).not.toContain("RAW-");

	engine.endInput();
	await engine.exited;
	h.recorder.reset();
	const again = await h.open(layout, { tools: [FIND] }, lines);
	maskRaw(again);
	h.recorder.script({ text: "Still done." });
	again.send(say("And now?"));
	await again.driveTurn();
	const rebuilt = h.recorder.chatBodies[0]!;
	expect(callsIn(rebuilt)).toEqual([KEPT, { command: "printf %s MASKED-X | wc -c" }]);
	expect(JSON.stringify(rebuilt)).not.toContain("RAW-");
}, 90_000);

test("a call's arguments are not kept when the core does not mask them", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, { tools: [FIND] });
	engine.masks = texts => (texts.includes("notes RAW-QUERY") ? [] : texts);
	h.recorder.script({ toolCall: { name: "search", arguments: WRITTEN } }, { text: "Done." });
	engine.send(say("Find the notes."));
	const { calls } = await engine.driveTurn({ onCall: (f: Frame) => toolResult(f.id, "Found it.") });

	expect(calls.map(f => f.arguments)).toEqual([WRITTEN]);
	const kept = callsInLines(coreLines(engine.seen))[0]!;
	expect(kept).toMatchObject({ limit: 3, exact: true, after: null, tags: [expect.any(String), 7] });
	expect(JSON.stringify(kept)).not.toContain("RAW-");
	expect(JSON.stringify(h.recorder.chatBodies[1])).not.toContain("RAW-");
}, 90_000);

test.each([
	["the wrong type", { query: "notes", limit: "RAW-LIMIT", scope: { folder: "RAW-FOLDER" } }],
	["no required field", { after: "RAW-AFTER" }],
])("a call refused for its arguments, with %s, is told so without their text as written", async (_name, written) => {
	const engine = await h.open(await makeLayout(), { tools: [FIND] });
	maskRaw(engine);
	h.recorder.script({ toolCall: { name: "search", arguments: written } }, { text: "Done." });
	engine.send(say("Find the notes."));
	const { calls } = await engine.driveTurn({ onCall: (f: Frame) => toolResult(f.id, "Found it.") });

	expect(calls).toEqual([]);
	const next = JSON.stringify(h.recorder.chatBodies[1]);
	expect(next).toContain("Validation failed");
	expect(next).toContain("MASKED-");
	expect(next).not.toContain("RAW-");
	expect(coreLines(engine.seen).join("\n")).not.toContain("RAW-");
}, 90_000);

test("a call refused for its arguments keeps none of their text when the core does not mask them", async () => {
	const engine = await h.open(await makeLayout(), { tools: [FIND] });
	engine.masks = texts => (texts.some(t => t.includes("RAW-")) ? [] : texts);
	h.recorder.script({ toolCall: { name: "search", arguments: { after: "RAW-AFTER" } } }, { text: "Done." });
	engine.send(say("Find the notes."));
	await engine.driveTurn({ onCall: (f: Frame) => toolResult(f.id, "Found it.") });

	const next = JSON.stringify(h.recorder.chatBodies[1]);
	expect(next).toContain("Validation failed");
	expect(next).not.toContain("RAW-");
	expect(coreLines(engine.seen).join("\n")).not.toContain("RAW-");
}, 90_000);
