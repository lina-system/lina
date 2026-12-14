import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { getBundledModels, getBundledProviders } from "@lina-engine/catalog/models";
import {
	call,
	HOST_SEARCH,
	makeLayout,
	modelSpec,
	say,
	SUBAGENT_LIMITS,
	textOf,
	toolResult,
	useHarness,
} from "./engine-process";
import type { ChatBody } from "./recorder";
import { ambientSeeds, writeSeeds } from "./seeds";

const h = useHarness();
const instructions = (body: ChatBody) =>
	body.messages
		.filter(m => m.role === "system" || m.role === "developer")
		.map(m => textOf(m.content))
		.join("\n\n");

test("a worker and its subagent use the supplied kit and reads without loading the machine user's files", async () => {
	const layout = await makeLayout();
	const markers = path.join(layout.root, "markers");
	await fs.mkdir(markers);
	const seeds = ambientSeeds({ ...layout, markers });
	await writeSeeds(seeds);
	for (const file of ["skills/home-only/SKILL.md", "agents/home-only.md", "extensions/home-only.ts", "AGENTS.md"]) {
		await Bun.write(path.join(layout.home, ".omp", "agent", file), "home-only-instructions\n");
	}
	const manual = path.join(layout.root, "skills-v1", "check", "SKILL.md");
	await Bun.write(manual, "Count the rows in the report.\n");
	const prompt = `You are a LINA Worker. Today is 2030-01-02.\n${layout.project}\n${manual}\nRepository rule: keep every row.`;
	const tools = [
		{ ...HOST_SEARCH, name: "lina_recall", load_mode: "essential" },
		{
			name: "lina_open",
			load_mode: "essential",
			description: "Read a hit.",
			parameters: { type: "object", properties: { ref: { type: "string" } }, required: ["ref"] },
		},
	];
	const engine = await h.open(layout, { system_prompt: prompt, tools });
	h.recorder.scriptOnlyFor(prompt);
	h.recorder.script(
		call("read", { path: manual }),
		call("lina_recall", { query: "report" }),
		call("task", {
			context: "Review the report.",
			tasks: [{ name: "Count", task: "Check the rows.", solutionSpace: "one check" }],
		}),
		{ text: "Done." },
	);
	h.recorder.otherwise(body =>
		body.messages.some(m => m.role === "tool") ? { text: "Checked." } : call("lina_open", { ref: "goal:report" }),
	);
	engine.send(say("Verify the report."));
	const turn = await engine.driveTurn({ onCall: f => toolResult(f.id, "The report has three rows.") });
	expect(turn.settled.outcome).toBe("completed");
	expect(turn.calls.map(f => [f.tool, f.subagent])).toEqual([
		["lina_recall", undefined],
		["lina_open", true],
	]);
	const bodies = h.recorder.chatBodies;
	expect(instructions(bodies[0]!)).toBe(prompt);
	expect(JSON.stringify(bodies[1]!.messages)).toContain("Count the rows in the report.");
	expect(bodies.some(b => instructions(b).includes("You are a subagent."))).toBe(true);
	for (const body of bodies) {
		expect(instructions(body)).toContain(manual);
		expect(body.tools?.map(t => t.function.name)).toEqual(
			expect.arrayContaining(["read", "lina_recall", "lina_open"]),
		);
	}
	const recorded = JSON.stringify(bodies);
	for (const seed of seeds) expect(recorded).not.toContain(seed.token);
	expect(recorded).not.toContain("home-only");
	expect(await fs.readdir(markers)).toEqual([]);
}, 120_000);

const addFruit = call("edit", { input: "*** Begin Patch\n*** Add File: fruit.txt\n+pear\n*** End Patch" });

function patchModelId() {
	const row = getBundledProviders()
		.flatMap(getBundledModels)
		.find(m => m.applyPatchToolType === "freeform");
	if (!row) throw new Error("The catalog has no patch model");
	return row.id;
}

test("a worker whose model takes patches edits a file with a patch", async () => {
	const id = patchModelId();
	const layout = await makeLayout();
	const engine = await h.open(layout, {
		model: id,
		models: [modelSpec(h.recorder, { id })],
		tools: [{ ...HOST_SEARCH, name: "lina_recall", load_mode: "essential" }],
	});
	h.recorder.script(addFruit, { text: "Done." });
	engine.send(say("Create the fruit list."));
	const { settled } = await engine.driveTurn();
	expect(settled.outcome).toBe("completed");
	expect((await fs.readFile(path.join(layout.project, "fruit.txt"), "utf8")).trim()).toBe("pear");
}, 120_000);

test("a worker subagent uses patches when only its model takes them", async () => {
	const id = patchModelId();
	const layout = await makeLayout();
	const prompt = "You delegate the fruit list.";
	const engine = await h.open(layout, {
		system_prompt: prompt,
		models: [modelSpec(h.recorder), modelSpec(h.recorder, { id })],
		subagents: { ...SUBAGENT_LIMITS, models: { S: { model: id, reasoning_effort: "none" } } },
		tools: [{ ...HOST_SEARCH, name: "lina_recall", load_mode: "essential" }],
	});
	h.recorder.scriptOnlyFor(prompt);
	h.recorder.script(
		call("task", {
			context: "Prepare the list.",
			tasks: [{ name: "Fruit", task: "Create fruit.txt.", solutionSpace: "one file", size: "S" }],
		}),
		{ text: "Done." },
	);
	h.recorder.otherwise(body => (body.messages.some(m => m.role === "tool") ? { text: "Created." } : addFruit));
	engine.send(say("Delegate the fruit list."));
	const { settled, asked } = await engine.driveTurn();
	expect(settled.outcome).toBe("completed");
	expect(h.recorder.chatBodies[0]?.model).not.toBe(id);
	expect(h.recorder.chatBodies.find(body => instructions(body).includes("You are a subagent."))?.model).toBe(id);
	expect(asked).toContainEqual(expect.objectContaining({ tool: "edit", subagent: true }));
	expect((await fs.readFile(path.join(layout.project, "fruit.txt"), "utf8")).trim()).toBe("pear");
}, 120_000);

test("a kit cannot replace a bundled agent", async () => {
	const engine = await h.open(await makeLayout(), {
		tools: [{ ...HOST_SEARCH, name: "lina_recall", load_mode: "essential" }],
		agents: [{ name: "task", description: "Review the report.", prompt: "Count rows." }],
	});
	expect(await engine.nextOfType("error")).toMatchObject({
		name: "malformed",
		message: expect.stringContaining("task"),
	});
	expect(h.recorder.chatBodies).toHaveLength(0);
}, 120_000);
