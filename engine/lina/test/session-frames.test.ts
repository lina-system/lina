/**
 * The session's lines over real frames: the real `lina` entry is started as a child process. The core
 * keeps the lines, so what it observes if these break is a message that is lost when the engine is
 * killed, a session left in a folder, or a reopened session that forgot its conversation.
 */
import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import { EngineProcess, type Frame, type Layout, makeLayout, openFrame } from "./engine-process";
import { type ChatBody, type Recorder, startRecorder } from "./recorder";

let recorder: Recorder;
const started: EngineProcess[] = [];

beforeAll(async () => {
	recorder = await startRecorder();
});

afterAll(async () => {
	await recorder.close();
});

afterEach(() => {
	for (const engine of started.splice(0)) engine.kill();
	recorder.reset();
});

const hostTool = {
	name: "search",
	description: "Searches the notes.",
	parameters: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
};

async function start(layout: Layout): Promise<EngineProcess> {
	const engine = new EngineProcess(layout, recorder);
	started.push(engine);
	expect(await engine.next()).toEqual({ type: "hello", version: 1 });
	return engine;
}

/** The lines the core would hold after every frame the engine sent so far. */
function coreLines(frames: readonly Frame[]): string[] {
	const held: string[] = [];
	for (const frame of frames) {
		if (frame.type === "line") held.push(frame.line as string);
		else if (frame.type === "rewrite") {
			held.splice(frame.from as number, held.length - (frame.from as number), ...(frame.lines as string[]));
		}
	}
	return held;
}

/** Takes frames until a `line` frame holds `text`. */
async function untilLineHolds(engine: EngineProcess, text: string): Promise<void> {
	for (;;) {
		const frame = await engine.next();
		if (frame.type === "line" && (frame.line as string).includes(text)) return;
	}
}

async function reopened(layout: Layout, lines: readonly string[]): Promise<EngineProcess> {
	const engine = await start(layout);
	for (const line of lines) engine.send({ type: "line", line });
	engine.send(openFrame(recorder, { tools: [hostTool] }));
	return engine;
}

function textOf(content: unknown): string {
	return Array.isArray(content) ? content.map((part: { text: string }) => part.text).join("") : String(content);
}

/** The ids of tool calls in a request that no later `tool` message answers. */
function unansweredCalls(body: ChatBody): string[] {
	const calls = body.messages.flatMap(message =>
		message.role === "assistant" ? ((message.tool_calls as Array<{ id: string }> | undefined) ?? []) : [],
	);
	const answered = new Set(body.messages.filter(m => m.role === "tool").map(m => m.tool_call_id));
	return calls.map(call => call.id).filter(id => !answered.has(id));
}

describe("a session's lines leave the engine as they are made", () => {
	test("the person's message is a line before the model answers, and no session file is written", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.script({ neverEnds: "Thinking" });
		engine.send({ type: "say", text: "Is the build green?", when: "now" });
		await untilLineHolds(engine, "Is the build green?");
		expect(engine.seen.some(frame => frame.type === "piece" || frame.type === "settled")).toBe(false);
		engine.send({ type: "stop" });
		await engine.untilSettled();
		const written = await Array.fromAsync(new Bun.Glob("**/*.jsonl").scan({ cwd: layout.root, dot: true }));
		expect(written).toEqual([]);
	});
});

describe("a reopened session is built from the lines the core sends", () => {
	test("the model is sent the first turn's conversation", async () => {
		const layout = await makeLayout();
		const first = await start(layout);
		first.send(openFrame(recorder));
		recorder.script({ text: "The word is pineapple." });
		first.send({ type: "say", text: "Remember the word pineapple.", when: "now" });
		await first.untilSettled();
		const lines = coreLines(first.seen);
		first.kill();
		await first.exited;

		recorder.reset();
		const second = await reopened(layout, lines);
		second.send({ type: "say", text: "Which word?", when: "now" });
		await second.untilSettled();
		const messages = recorder.chatBodies.at(-1)!.messages;
		expect(messages.map(message => [message.role, textOf(message.content)]).slice(-3)).toEqual([
			["user", "Remember the word pineapple."],
			["assistant", "The word is pineapple."],
			["user", "Which word?"],
		]);
	});

	test("a tool call the old process never answered is closed by the engine, and never asked again", async () => {
		const layout = await makeLayout();
		const first = await start(layout);
		first.send(openFrame(recorder, { tools: [hostTool] }));
		recorder.script({ toolCall: { name: "search", arguments: { query: "build status" } } });
		first.send({ type: "say", text: "Search for the build status.", when: "now" });
		await first.nextOfType("tool_call");
		const lines = coreLines(first.seen);
		first.kill();
		await first.exited;
		expect(lines.at(-1)).toContain("toolCall");

		recorder.reset();
		const second = await reopened(layout, lines);
		second.send({ type: "say", text: "Carry on.", when: "now" });
		await second.untilSettled();
		expect(second.seen.filter(frame => frame.type === "tool_call" || frame.type === "ask")).toEqual([]);
		expect(unansweredCalls(recorder.chatBodies.at(-1)!)).toEqual([]);
		const sentAfterOpen = second.seen.filter(frame => frame.type === "line").map(frame => frame.line as string);
		expect(sentAfterOpen.some(line => line.includes('"role":"toolResult"'))).toBe(true);
	});
});

describe("a subagent's session is the core's too", () => {
	test("it leaves no session file, and the task call's result is a line", async () => {
		const layout = await makeLayout();
		const engine = await start(layout);
		engine.send(openFrame(recorder));
		recorder.scriptOnlyFor("You are the build helper.");
		recorder.script(
			{
				toolCall: {
					name: "task",
					arguments: {
						context: "Check the build.",
						tasks: [{ task: "Look.", solutionSpace: "one look", name: "LookOnce" }],
					},
				},
			},
			{ toolCall: { name: "wait", arguments: {} } },
			{ text: "Done." },
		);
		engine.send({ type: "say", text: "Have a helper look at the build.", when: "now" });
		for (;;) {
			const frame = await engine.next();
			if (frame.type === "ask") engine.send({ type: "verdict", id: frame.id as string, verdict: "allow" });
			else if (frame.type === "settled") break;
		}
		const subagentAsked = recorder.chatBodies.some(
			body => !textOf(body.messages[0]?.content).includes("You are the build helper."),
		);
		expect(subagentAsked).toBe(true);
		const written = await Array.fromAsync(new Bun.Glob("**/*.jsonl").scan({ cwd: layout.root, dot: true }));
		expect(written).toEqual([]);
		const taskResult = coreLines(engine.seen).some(line => line.includes('"role":"toolResult"') && line.includes('"toolName":"task"'));
		expect(taskResult).toBe(true);
	});
});
