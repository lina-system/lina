/** Prompt contract checks on the actual runtime-assembled subagent input and `tool_search` prefix stability (lina#1034). */
import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import subagentBlock from "../subagent-block.md" with { type: "text" };
import toolSearchDescription from "../tool-search.md" with { type: "text" };
import { call, HOST_SEARCH, makeLayout, say, textOf, toolResult, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const ROOT = "You are the build helper.";
const REPO_ROOT = path.resolve(import.meta.dir, "../../..");
const systemText = (b: ChatBody) =>
	b.messages
		.filter(m => m.role === "system" || m.role === "developer")
		.map(m => textOf(m.content))
		.join("\n\n");
const isLead = (b: ChatBody) => systemText(b) === ROOT;
const SUBAGENT_BLOCK_BUDGET_CHARS = 2_000;
const TOOL_SEARCH_BUDGET_CHARS = 500;
const scalarChars = (text: string) => [...text].length;

/** Runs the exact rules from `scripts/ci/check_old_names.py` (including `storage/postgres/renames.tsv`). */
function assertNoOldNames(items: Array<{ label: string; text: string }>) {
	const script = `
import importlib.util, json, sys
from pathlib import Path
root = Path(sys.argv[1])
spec = importlib.util.spec_from_file_location("check_old_names", root / "scripts/ci/check_old_names.py")
mod = importlib.util.module_from_spec(spec)
sys.modules["check_old_names"] = mod
spec.loader.exec_module(mod)
rules = list(mod.RULES)
if (root / mod.MAP).is_file():
    sr = mod.store_rule(root)
    if sr:
        rules.append(sr)
errors = []
for item in json.loads(sys.stdin.read()):
    for lineno, line in enumerate(item["text"].splitlines(), 1):
        for rule in rules:
            m = rule.pattern.search(line)
            if m:
                errors.append(f"{item['label']}:{lineno}: old {rule.kind} name {m.group(0)!r}")
if errors:
    print("\\n".join(errors), file=sys.stderr)
    sys.exit(1)
`;
	const proc = Bun.spawnSync(["python3", "-c", script, REPO_ROOT], {
		stdin: Buffer.from(JSON.stringify(items), "utf8"),
		stdout: "pipe",
		stderr: "pipe",
	});
	expect(proc.exitCode, `old names found in model input:\n${proc.stderr.toString("utf8")}`).toBe(0);
}

function assertByteIdenticalPrefix(bodies: ChatBody[]) {
	const first = bodies[0]!;
	const firstTools = JSON.stringify(first.tools);
	for (let i = 1; i < bodies.length; i++) {
		const body = bodies[i]!;
		expect(JSON.stringify(body.tools)).toBe(firstTools);
		expect(JSON.stringify(body.messages.slice(0, first.messages.length))).toBe(JSON.stringify(first.messages));
	}
}

describe("prompt contract in lina-agent-runtime", () => {
	test("subagent block and tool_search templates stay inside scalar-char budgets and free of old names", () => {
		expect(scalarChars(subagentBlock)).toBeLessThanOrEqual(SUBAGENT_BLOCK_BUDGET_CHARS);
		expect(scalarChars(toolSearchDescription)).toBeLessThanOrEqual(TOOL_SEARCH_BUDGET_CHARS);
		assertNoOldNames([
			{ label: "subagent-block.md", text: subagentBlock },
			{ label: "tool-search.md", text: toolSearchDescription },
		]);
	});

	test("runtime-assembled subagent input keeps the lead prefix, fixed tool order, and no old names", async () => {
		const layout = await makeLayout();
		const notesTool = {
			...HOST_SEARCH,
			name: "notes_find",
			description: "Search orchard notes for a phrase.",
			load_mode: "discoverable",
		};
		const engine = await h.open(layout, { tools: [HOST_SEARCH, notesTool] });
		h.recorder.scriptOnlyFor(ROOT);
		h.recorder.script(
			call("task", {
				context: "Inspect the notes.",
				tasks: [{ task: "Check orchard.", solutionSpace: "one look", name: "Orchard" }],
			}),
			{ text: "Done." },
		);
		h.recorder.otherwise(() => ({ text: "Checked." }));
		engine.send(say("Inspect the notes."));
		await engine.driveTurn({ onCall: f => toolResult(f.id, "Found.") });

		const lead = h.recorder.chatBodies.find(isLead)!;
		const sub = h.recorder.chatBodies.find(b => !isLead(b))!;
		expect(lead).toBeDefined();
		expect(sub).toBeDefined();

		const subSys = systemText(sub);
		expect(subSys.startsWith(ROOT)).toBe(true);
		const block = subSys.slice(ROOT.length).trim();
		expect(scalarChars(block)).toBeLessThanOrEqual(SUBAGENT_BLOCK_BUDGET_CHARS);
		expect(block).toContain("You are a subagent.");
		expect(block).toContain("Inspect the notes.");
		expect(JSON.stringify(sub.tools)).toBe(JSON.stringify(lead.tools));

		assertNoOldNames([
			{ label: "lead.system", text: systemText(lead) },
			{ label: "subagent.system", text: subSys },
			{ label: "subagent.tools", text: JSON.stringify(sub.tools) },
		]);
	}, 120_000);

	test("tool_search preserves a byte-identical prefix and tool list across lookup and next turn", async () => {
		const layout = await makeLayout();
		const notesTool = {
			...HOST_SEARCH,
			name: "notes_find",
			description: "Retrieve 한글𐐷 orchard notes.",
			load_mode: "discoverable",
		};
		const engine = await h.open(layout, { tools: [HOST_SEARCH, notesTool] });
		h.recorder.script(
			call("tool_search", { query: "notes_find" }),
			call("notes_find", { query: "한글𐐷" }),
			{ text: "Done." },
		);
		engine.send(say("Find orchard notes."));
		await engine.driveTurn({ onCall: f => toolResult(f.id, "Found pears.") });

		const bodies = h.recorder.chatBodies;
		expect(bodies).toHaveLength(3);
		const firstToolNames = bodies[0]!.tools!.map(t => t.function.name);
		expect(firstToolNames).toContain("tool_search");
		expect(firstToolNames).not.toContain("notes_find");
		// Prefix bytes and ordered tool-list JSON stay identical after tool_search returns the schema.
		assertByteIdenticalPrefix(bodies);
		// Only the appended tool result carries the discovered schema.
		const lookupResult = textOf(bodies[1]!.messages.filter(m => m.role === "tool").at(-1)?.content);
		expect(JSON.parse(lookupResult)).toMatchObject({
			name: "notes_find",
			description: notesTool.description,
			parameters: notesTool.parameters,
		});
		expect(JSON.stringify(bodies[0]!.tools)).not.toContain(notesTool.description);
	}, 90_000);
});
