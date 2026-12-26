// @vitest-environment node
// The payloads the agent panel reads, as the core's contracts write them: contracts/openapi generates the client types,
// and CI fails when the two differ. No field may carry the agent's state as a number, a step or a mood name (lina#1982).
import { join } from "node:path";
import { API, IndexKind, isStringLiteralType, isUnionType, ModuleKind, ModuleResolutionKind, ScriptTarget, TypeFlags, type Type } from "typescript/sync";
import { afterAll, expect, test } from "vitest";

interface Field { readonly path: string; readonly numeric: boolean; readonly words: readonly string[] }

const CLIENT = join(import.meta.dirname, "../../client/src/api/client.ts");
const compiler = new API();
afterAll(() => compiler.close());
const program = compiler.createProgram([CLIENT], { strict: true, noEmit: true, skipLibCheck: true, target: ScriptTarget.ES2022, module: ModuleKind.ESNext, moduleResolution: ModuleResolutionKind.Bundler, allowImportingTsExtensions: true });
const { checker } = program.getProject(), exported = checker.getExportsOfModule(checker.getSymbolOfSourceFile(CLIENT)!);

function fieldsOf(name: string): Field[] {
  const symbol = exported.find((each) => each.name === name);
  if (!symbol) throw new Error(`client.ts exports no ${name}`);
  const found: Field[] = [];
  const visit = (type: Type, path: string, above: readonly number[]): void => {
    if (above.includes(type.id)) return;
    const parts = isUnionType(type) ? type.getTypes() : [type];
    if (path) found.push({ path, numeric: parts.some((part) => (part.flags & TypeFlags.NumberLike) !== 0), words: parts.flatMap((part) => (isStringLiteralType(part) ? [part.value] : [])) });
    for (const part of parts) {
      if (!(part.flags & TypeFlags.Object)) continue;
      const element = checker.getIndexTypeOfType(part, IndexKind.Number);
      if (element) { visit(element, `${path}[]`, [...above, type.id]); continue; }
      for (const property of checker.getPropertiesOfType(part)) visit(checker.getTypeOfSymbol(property), path ? `${path}.${property.name}` : property.name, [...above, type.id]);
    }
  };
  visit(checker.getDeclaredTypeOfSymbol(symbol), "", []);
  return found;
}

// core/src/memory/bonds.rs: MoodName and AffectionStep, and the fields that hold them.
const STATE_FIELD = /mood|affection|bond|closeness|intimacy|feeling|emotion|energy|strength/i;
const STATE_WORDS = ["annoyed", "hurt", "lonely", "glad", "flustered", "distant", "guarded", "steady", "warm", "close"];

// Each is about the work: a time, a count, a cost, an order or a value a monitor reads. Add a new one only when it is one too.
test("the panel's payloads hold no number but those about the work", () => {
  const numbers = ["AgentCard", "AgentSettings", "GoalItem", "Automation", "NotebookEntries", "AgentTalkHistory"].flatMap((name) => fieldsOf(name).filter((field) => field.numeric).map((field) => `${name}.${field.path}`).sort());
  expect(numbers).toEqual([
    "AgentCard.last_message_at",
    ...["decisions[].data.n", "decisions[].data.quiet_seconds", "decisions[].tier", "finish.decisions[].data.n", "finish.decisions[].data.quiet_seconds", "finish.decisions[].decision",
      "finish.delegated[].n", "finish.not_proven[].n", "finish.proven[].n", "pause.pending_runs", "pause.untracked_runs", "receipt.cost", "receipt.failed_calls", "receipt.tokens",
      "since", "tasks_planned", "tasks_verified", "waits[].until"].map((path) => `GoalItem.goal.${path}`),
    "GoalItem.since",
    ...["crossed_at", "crossed_value", "deadline", "ended_at", "fires[].at", "fires[].gap_from", "fires[].gap_to", "fires[].missed", "fires[].reading", "fires[].slot",
      "next_run", "promised_report_at", "promised_reported_at", "revision", "threshold"].map((path) => `Automation.${path}`),
    ...["edit_version", "outcome.results[].n", "outcome.saved.added[].n", "outcome.saved.decided", "outcome.saved.dropped[]", "parts[].size", "question.answered_at", "resets_at",
      "timestamp", "tools[].decision", "tools[].ms"].map((path) => `AgentTalkHistory.messages[].${path}`),
  ]);
});

test.each(["AgentCard", "AgentSettings", "GoalItem", "Automation", "NotebookEntries", "AgentTalkHistory"])("%s names no agent state", (name) => {
  const fields = fieldsOf(name);
  expect(fields.length).toBeGreaterThan(3);
  expect(fields.filter((field) => STATE_FIELD.test(field.path) || field.words.some((word) => STATE_WORDS.includes(word)))).toEqual([]);
});
