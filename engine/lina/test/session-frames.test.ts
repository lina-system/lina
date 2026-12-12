/** Session line emission, reopen replay, and subagent isolation over real frames. */
import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { coreLines, type EngineProcess, HOST_SEARCH, makeLayout, say, textOf, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();

async function untilLineHolds(engine: EngineProcess, text: string): Promise<void> {
	for (;;) {
		const frame = await engine.next();
		if (frame.type === "line" && (frame.line as string).includes(text)) return;
	}
}

function unansweredCalls(body: ChatBody): string[] {
	const calls = body.messages.flatMap(m => (m.role === "assistant" ? ((m.tool_calls as Array<{ id: string }> | undefined) ?? []) : []));
	const answered = new Set(body.messages.filter(m => m.role === "tool").map(m => m.tool_call_id));
	return calls.map(c => c.id).filter(id => !answered.has(id));
}

describe("a session's lines leave the engine as they are made", () => {
	test("the person's message is a line before the model answers, and no session file is written", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		h.recorder.script({ neverEnds: "Thinking" });
		engine.send(say("Is the build green?"));
		await untilLineHolds(engine, "Is the build green?");
		expect(engine.seen.some(f => f.type === "piece" || f.type === "settled")).toBe(false);
		engine.send({ type: "stop" });
		await engine.untilSettled();
		expect(await Array.fromAsync(new Bun.Glob("**/*.jsonl").scan({ cwd: layout.root, dot: true }))).toEqual([]);
	});
});

describe("a reopened session is built from the lines the core sends", () => {
	test("the model is sent the first turn's conversation", async () => {
		const layout = await makeLayout();
		const first = await h.open(layout);
		h.recorder.script({ text: "The word is pineapple." });
		first.send(say("Remember the word pineapple."));
		await first.untilSettled();
		const lines = coreLines(first.seen);
		first.kill();
		await first.exited;

		h.recorder.reset();
		const second = await h.open(layout, { tools: [HOST_SEARCH] }, lines);
		second.send(say("Which word?"));
		await second.untilSettled();
		const messages = h.recorder.chatBodies.at(-1)!.messages;
		expect(messages.map(m => [m.role, textOf(m.content)]).slice(-3)).toEqual([
			["user", "Remember the word pineapple."],
			["assistant", "The word is pineapple."],
			["user", "Which word?"],
		]);
	});

	test("a tool call the old process never answered is closed by the engine, and never asked again", async () => {
		const layout = await makeLayout();
		const first = await h.open(layout, { tools: [HOST_SEARCH] });
		h.recorder.script({ toolCall: { name: "search", arguments: { query: "build status" } } });
		first.send(say("Search for the build status."));
		await first.nextOfType("tool_call");
		const lines = coreLines(first.seen);
		first.kill();
		await first.exited;
		expect(lines.at(-1)).toContain("toolCall");

		h.recorder.reset();
		const second = await h.open(layout, { tools: [HOST_SEARCH] }, lines);
		second.send(say("Carry on."));
		await second.untilSettled();
		expect(second.seen.filter(f => f.type === "tool_call" || f.type === "ask")).toEqual([]);
		expect(unansweredCalls(h.recorder.chatBodies.at(-1)!)).toEqual([]);
		const sentAfterOpen = second.framesOf("line").map(f => f.line as string);
		expect(sentAfterOpen.some(l => l.includes('"role":"toolResult"'))).toBe(true);
	});
});

describe("a subagent's session is the core's too", () => {
	test("it leaves no session file, and the task call's result is a line", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		h.recorder.scriptOnlyFor("You are the build helper.");
		h.recorder.script(
			{ toolCall: { name: "task", arguments: { context: "Check the build.", tasks: [{ task: "Look.", solutionSpace: "one look", name: "LookOnce" }] } } },
			{ toolCall: { name: "wait", arguments: {} } },
			{ text: "Done." },
		);
		engine.send(say("Have a helper look at the build."));
		await engine.driveTurn();
		expect(h.recorder.chatBodies.some(b => !textOf(b.messages[0]?.content).includes("You are the build helper."))).toBe(true);
		expect(await Array.fromAsync(new Bun.Glob("**/*.jsonl").scan({ cwd: layout.root, dot: true }))).toEqual([]);
		expect(coreLines(engine.seen).some(l => l.includes('"role":"toolResult"') && l.includes('"toolName":"task"'))).toBe(true);
	});

	async function subagentTurn(answer: string) {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		h.recorder.scriptOnlyFor("You are the build helper.");
		h.recorder.script(
			{ toolCall: { name: "task", arguments: { context: "Check the build.", tasks: [{ task: "Look.", solutionSpace: "one look", name: "LookOnce" }] } } },
			{ text: "Done." },
		);
		h.recorder.otherwise(() => ({ text: answer }));
		engine.send(say("Have a helper look at the build."));
		await engine.driveTurn();
		const seen = h.recorder.chatBodies.at(-1)!.messages.filter(m => m.role === "tool").map(m => textOf(m.content)).join("\n");
		return { layout, seen };
	}

	test("its answer is kept in no file of the engine home or the temp folder", async () => {
		const answer = "The build is green, said the helper.";
		const { layout, seen } = await subagentTurn(answer);
		expect(seen).toContain(answer);
		const held: string[] = [];
		for (const root of [layout.engineHome, layout.tmp]) {
			for (const file of await Array.fromAsync(new Bun.Glob("**/*").scan({ cwd: root, dot: true }))) {
				if (file.includes("bun-")) continue;
				if ((await Bun.file(path.join(root, file)).text()).includes(answer)) held.push(file);
			}
		}
		expect(held).toEqual([]);
		expect(await Array.fromAsync(new Bun.Glob("sessions/**/*").scan({ cwd: layout.engineHome, dot: true }))).toEqual([]);
	});

	test("a long answer reaches the lead whole, with no pointer to a file", async () => {
		const answer = `${"One more line of the build log.\n".repeat(1500)}The last line.`;
		const { seen } = await subagentTurn(answer);
		expect(seen).toContain("The last line.");
		expect(seen).not.toContain("agent://");
	});

	for (const [limit, body] of [
		["5000 lines", "a short line\n".repeat(6000)],
		["500000 bytes", `${"x".repeat(599)}\n`.repeat(1000)],
	] as const) {
		test(`an answer over ${limit} reaches the lead as its end, with a notice and no pointer to a file`, async () => {
			const { seen } = await subagentTurn(`FIRST-LINE\n${body}The last line.`);
			expect(seen).toContain("The last line.");
			expect(seen).not.toContain("FIRST-LINE");
			expect(seen).toContain("only its end is shown");
			expect(seen).not.toContain("agent://");
		});
	}
});
