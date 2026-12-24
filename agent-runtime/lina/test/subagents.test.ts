/** A subagent the `task` tool starts is its turn narrowed: the turn's prompt and tools, the core's limits (lina#582). */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { call, coreLines, type EngineProcess, type Frame, HOST_SEARCH, type Layout, makeLayout, SUBAGENT_LIMITS, say, textOf, toolResult, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const ROOT = "You are the build helper.";
const systemText = (b: ChatBody) => b.messages.filter(m => m.role === "system" || m.role === "developer").map(m => textOf(m.content)).join("\n\n");
const isLead = (b: ChatBody) => systemText(b) === ROOT;
const assignment = (b: ChatBody) => b.messages.filter(m => m.role === "user").map(m => textOf(m.content)).join("\n");
const subagentBodies = () => h.recorder.chatBodies.filter(b => !isLead(b));
const of = (name: string) => subagentBodies().filter(b => assignment(b).includes(`Look ${name}.`));
const tasks = (...names: string[]) => call("task", {
	context: "Check the build.", tasks: names.map(name => ({ task: `Look ${name}.`, solutionSpace: "one look", name })),
});
const readNotes = call("read", { path: "notes.txt" });
const lastTool = (b: ChatBody) => JSON.stringify(b.messages.filter(m => m.role === "tool"));
const ENGINE_PROMPT = ["omp's trusted coding assistant", "⁂ Coop", "⁂ Completion", "# Engineering", "Main agent"];

async function layoutWithNotes(): Promise<Layout> {
	const layout = await makeLayout();
	await Bun.write(path.join(layout.project, "notes.txt"), "The notes.\n");
	return layout;
}

/** The lead plays `lead`; each subagent reads the notes `reads` times, then answers. */
function play(lead: Parameters<typeof h.recorder.script>, reads: number) {
	h.recorder.scriptOnlyFor(ROOT);
	h.recorder.script(...lead);
	h.recorder.otherwise(body => (body.messages.filter(m => m.role === "tool").length < reads ? readNotes : { text: "Looked." }));
}

async function turn(engine: EngineProcess, text = "check the build") {
	engine.send(say(text));
	return engine.driveTurn({ onCall: f => toolResult(f.id, "The last build passed.") });
}

describe("the subagent's request is the lead's, narrowed", () => {
	test("its system text is the lead's byte for byte, then one block with its role and the call's context", async () => {
		const engine = await h.open(await layoutWithNotes(), { tools: [HOST_SEARCH] });
		play([tasks("A"), { text: "Done." }], 1);
		await turn(engine);
		const [lead, sub] = [h.recorder.chatBodies[0]!, subagentBodies()[0]!];
		expect(systemText(sub).startsWith(ROOT)).toBe(true);
		const block = systemText(sub).slice(ROOT.length);
		expect(block).toContain("You are a subagent.");
		expect(block).toContain("Check the build.");
		expect(block).toContain("Worker agent: delegated tasks.");
		for (const phrase of ENGINE_PROMPT) expect(JSON.stringify(sub)).not.toContain(phrase);
		expect(assignment(sub)).toContain("Look A.");
		expect(lead.messages[0]).toEqual({ role: "system", content: ROOT });
	}, 120_000);

	test("a subagent_prompt takes the place of the lead's system text, and no word of the lead's own reaches it", async () => {
		const lead = `${ROOT}\n\n## Private state\nStill annoyed.`;
		const engine = await h.open(await layoutWithNotes(), { system_prompt: lead, subagent_prompt: ROOT });
		h.recorder.scriptOnlyFor(lead);
		h.recorder.script(tasks("A"), { text: "Done." });
		h.recorder.otherwise(() => ({ text: "Looked." }));
		await turn(engine);
		const [asked, sub, answered] = h.recorder.chatBodies;
		expect(h.recorder.chatBodies).toHaveLength(3);
		for (const body of [asked!, answered!]) expect(systemText(body)).toBe(lead);
		expect(systemText(sub!)).toStartWith(`${ROOT}\n\nYou are a subagent.`);
		expect(JSON.stringify(sub)).not.toContain("Still annoyed.");
	}, 120_000);

	test("its tools are the lead's: the same names, schemas and descriptions in the same order", async () => {
		const agents = [{ name: "checker", description: "Checks one claim against the notes.", prompt: "You check one claim." }];
		const engine = await h.open(await layoutWithNotes(), { tools: [HOST_SEARCH], agents });
		play([tasks("A"), { text: "Done." }], 0);
		await turn(engine);
		const [lead, sub] = [h.recorder.chatBodies[0]!, subagentBodies()[0]!];
		console.log(`lead tools: ${lead.tools?.map(t => t.function.name).join(", ")}`);
		expect(sub.tools?.map(t => t.function.name)).toEqual(lead.tools?.map(t => t.function.name));
		expect(JSON.stringify(sub.tools)).toBe(JSON.stringify(lead.tools));
	}, 120_000);

	test("an agent the core gives is offered by name and its prompt is the role, and an agent file on disk is not offered", async () => {
		const layout = await layoutWithNotes();
		await Bun.write(path.join(layout.project, ".omp", "agents", "disk-checker.md"),
			"---\nname: disk-checker\ndescription: Checks claims from a file on disk.\n---\nYou are the disk checker.\n");
		await Bun.write(path.join(layout.home, ".omp", "agent", "agents", "home-checker.md"),
			"---\nname: home-checker\ndescription: Checks claims from the home folder.\n---\nYou are the home checker.\n");
		const agents = [{ name: "checker", description: "Checks one claim against the notes.", prompt: "You check one claim against the notes." }];
		const engine = await h.open(layout, { agents });
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(call("task", { context: "Check the build.", tasks: [{ task: "Look A.", solutionSpace: "one look", name: "A", agent: "checker" }] }), { text: "Done." });
		h.recorder.otherwise(() => ({ text: "Looked." }));
		await turn(engine);
		const task = h.recorder.chatBodies[0]!.tools!.find(t => t.function.name === "task")!;
		expect(JSON.stringify(task)).toContain("Checks one claim against the notes.");
		for (const absent of ["disk-checker", "home-checker", "Checks claims from"]) expect(JSON.stringify(h.recorder.chatBodies)).not.toContain(absent);
		const sub = subagentBodies()[0]!;
		expect(systemText(sub).slice(ROOT.length)).toContain("You check one claim against the notes.");
		expect(systemText(sub)).not.toContain("Worker agent: delegated tasks.");
	}, 120_000);
});

describe("every call of a subagent is asked of the core, marked as its own", () => {
	test("an engine tool and a host tool are asked with subagent, and the host tool's call carries it too", async () => {
		const engine = await h.open(await layoutWithNotes(), { tools: [HOST_SEARCH] });
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(call("search", { query: "lead" }), tasks("A"), { text: "Done." });
		h.recorder.otherwise(body => {
			const done = body.messages.filter(m => m.role === "tool").length;
			return done === 0 ? readNotes : done === 1 ? call("search", { query: "sub" }) : { text: "Looked." };
		});
		const { asked, calls } = await turn(engine);
		expect(asked.map(f => ({ tool: f.tool, subagent: f.subagent }))).toEqual([
			{ tool: "task", subagent: undefined }, { tool: "read", subagent: true }, { tool: "search", subagent: true },
		]);
		expect(asked.find(f => f.tool === "search")).toMatchObject({ tier: "read" });
		expect(calls.map(f => ({ query: (f.arguments as { query: string }).query, subagent: f.subagent }))).toEqual([
			{ query: "lead", subagent: undefined }, { query: "sub", subagent: true },
		]);
	}, 120_000);
});

test("an invalid size rejects the batch before any subagent request", async () => {
	const engine = await h.open(await makeLayout());
	play([call("task", { context: "Check the build.", tasks: [
		{ name: "First", task: "Look A.", solutionSpace: "one look", size: "S" },
		{ name: "Second", task: "Look B.", solutionSpace: "one look", size: "m" },
	] }), { text: "Done." }], 0);
	await turn(engine);
	expect(subagentBodies()).toHaveLength(0);
	expect(h.recorder.chatBodies).toHaveLength(2);
	expect(lastTool(h.recorder.chatBodies[1]!)).toContain("size");
}, 120_000);

describe("the core's limits hold exactly", () => {
	test("at_once: one subagent at a time runs, and the next starts when it ends", async () => {
		const engine = await h.open(await layoutWithNotes(), { subagents: { ...SUBAGENT_LIMITS, at_once: 1 } });
		play([tasks("A", "B", "C"), { text: "Done." }], 2);
		await turn(engine);
		const order = subagentBodies().map(b => ["A", "B", "C"].find(n => assignment(b).includes(`Look ${n}.`)));
		console.log(`subagent requests in order: ${order.join(" ")}`);
		expect(order).toHaveLength(9);
		for (const name of ["A", "B", "C"]) {
			const at = order.indexOf(name);
			expect(order.slice(at, at + 3)).toEqual([name, name, name]);
		}
	}, 120_000);

	test("answers: a subagent makes that many requests and its result says it ran out, with what it wrote", async () => {
		const engine = await h.open(await layoutWithNotes(), { subagents: { ...SUBAGENT_LIMITS, answers: 2 } });
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(tasks("A"), { text: "Done." });
		// Never done on its own: it reads again each time, up to a cap that only the engine's own budget would reach.
		h.recorder.otherwise(body => (body.messages.filter(m => m.role === "tool").length < 10 ? { parts: [{ text: "Still looking." }, readNotes] } : { text: "Looked." }));
		await turn(engine);
		expect(of("A")).toHaveLength(2);
		const result = lastTool(h.recorder.chatBodies.filter(isLead).at(-1)!);
		expect(result).toContain("ran out of answers");
		expect(result).toContain("Still looking.");
		expect(engine.framesOf("usage").filter(f => f.subagent === true)).toHaveLength(2);
	}, 120_000);

	test("turn_requests: the turn's subagents make that many in all, and a later task call of the turn is refused", async () => {
		const engine = await h.open(await layoutWithNotes(), { subagents: { ...SUBAGENT_LIMITS, turn_requests: 3 } });
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(tasks("A", "B"), tasks("C"), { text: "Done." });
		h.recorder.otherwise(body => (body.messages.filter(m => m.role === "tool").length < 10 ? readNotes : { text: "Looked." }));
		await turn(engine);
		expect(subagentBodies()).toHaveLength(3);
		expect(of("C")).toHaveLength(0);
		const leads = h.recorder.chatBodies.filter(isLead);
		expect(lastTool(leads[1]!)).toContain("are used up");
		expect(lastTool(leads[2]!)).toContain("no more can start in this turn");
		expect(engine.framesOf("usage").filter(f => f.subagent === true)).toHaveLength(3);
	}, 120_000);

	test("the counts start again with each turn", async () => {
		const engine = await h.open(await layoutWithNotes(), { subagents: { ...SUBAGENT_LIMITS, turn_requests: 2 } });
		play([tasks("A"), { text: "Done." }, tasks("B"), { text: "Done." }], 1);
		await turn(engine, "one");
		await turn(engine, "two");
		expect(of("A")).toHaveLength(2);
		expect(of("B")).toHaveLength(2);
	}, 120_000);

	test("depth: a subagent at the depth the core sets has task, its call is asked of the core, and it starts nothing", async () => {
		const engine = await h.open(await layoutWithNotes());
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(tasks("A"), { text: "Done." });
		h.recorder.otherwise(body => (assignment(body).includes("Look A.") && !body.messages.some(m => m.role === "tool") ? tasks("B") : { text: "Looked." }));
		const { asked } = await turn(engine);
		const [lead, sub] = [h.recorder.chatBodies[0]!, of("A")[0]!];
		expect(JSON.stringify(sub.tools)).toBe(JSON.stringify(lead.tools));
		expect(asked.filter(f => f.tool === "task").map(f => f.subagent)).toEqual([undefined, true]);
		expect(of("B")).toHaveLength(0);
		expect(lastTool(of("A")[1]!)).toContain("cannot start a subagent");
	}, 120_000);
});

describe("hold reaches subagents", () => {
	test("two running subagents make no request after hold, and held is sent once", async () => {
		const engine = await h.open(await layoutWithNotes());
		play([tasks("A", "B"), { text: "Done." }], 1);
		engine.send(say("check the build"));
		const reads: Frame[] = [];
		for (;;) {
			const frame = await engine.next();
			if (frame.type !== "ask") continue;
			if (frame.tool === "read") reads.push(frame);
			else engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
			if (reads.length === 2) break;
		}
		// Both subagents wait between requests, on the verdict for their read.
		const before = h.recorder.chatBodies.length;
		engine.send({ type: "hold" });
		for (const ask of reads) engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		await engine.nextOfType("held");
		await Bun.sleep(1_000);
		expect(h.recorder.chatBodies).toHaveLength(before);
		expect(engine.framesOf("held")).toHaveLength(1);
		expect(engine.framesOf("settled")).toEqual([]);
		const stored = coreLines(engine.seen).join("\n");
		expect(stored).toContain("was paused before it finished");
	}, 120_000);

	test.each([{}, { hard: true }])("a hold %p that keeps subagents lets them end whole, and held comes after them", async how => {
		const engine = await h.open(await layoutWithNotes());
		play([tasks("A", "B"), { text: "Never sent." }], 1);
		engine.send(say("check the build"));
		const reads: Frame[] = [];
		while (reads.length < 2) {
			const frame = await engine.nextOfType("ask");
			if (frame.tool === "read") reads.push(frame);
			else engine.send({ type: "verdict", id: frame.id, verdict: "allow" });
		}
		engine.send({ type: "hold", keep_subagents: true, ...how });
		for (const ask of reads) engine.send({ type: "verdict", id: ask.id, verdict: "allow" });
		await engine.nextOfType("held");
		expect(of("A")).toHaveLength(2);
		expect(of("B")).toHaveLength(2);
		expect(h.recorder.chatBodies.filter(isLead)).toHaveLength(1);
		const stored = coreLines(engine.seen).join("\n");
		expect(stored).toContain("Looked.");
		expect(stored).not.toContain("was paused before it finished");
	}, 120_000);
});

describe("an agent file on disk is not read", () => {
	test("with no agents given, the task tool offers what the engine bundles and nothing from disk", async () => {
		const layout = await layoutWithNotes();
		await fs.mkdir(path.join(layout.project, ".omp", "agents"), { recursive: true });
		await Bun.write(path.join(layout.project, ".omp", "agents", "disk-checker.md"), "---\nname: disk-checker\ndescription: Checks claims from a file on disk.\n---\nYou are the disk checker.\n");
		const engine = await h.open(layout);
		h.recorder.script({ text: "Done." });
		await turn(engine);
		const task = JSON.stringify(h.recorder.chatBodies[0]!.tools!.find(t => t.function.name === "task"));
		expect(task).toContain("General-purpose subagent");
		expect(task).not.toContain("disk-checker");
	}, 120_000);
});
