// @vitest-environment node
// The payloads the agent panel reads, as the core's contracts write them: contracts/openapi generates the client types,
// and CI fails when the two differ. No field may carry the agent's state as a number, a step or a mood name (lina#1982).
import { join } from "node:path";
import ts from "typescript";
import { expect, test } from "vitest";

interface Field { readonly path: string; readonly numeric: boolean; readonly words: readonly string[] }

const API = join(import.meta.dirname, "../../client/src/api/client.ts");
const program = ts.createProgram([API], { strict: true, noEmit: true, skipLibCheck: true, target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext, moduleResolution: ts.ModuleResolutionKind.Bundler, allowImportingTsExtensions: true });
const checker = program.getTypeChecker(), exported = checker.getExportsOfModule(checker.getSymbolAtLocation(program.getSourceFile(API)!)!);

function fieldsOf(name: string): Field[] {
  const symbol = exported.find((each) => each.name === name);
  if (!symbol) throw new Error(`client.ts exports no ${name}`);
  const found: Field[] = [];
  const visit = (type: ts.Type, path: string, above: readonly ts.Type[]): void => {
    if (above.includes(type)) return;
    const parts = type.isUnion() ? type.types : [type];
    if (path) found.push({ path, numeric: parts.some((part) => part.flags & ts.TypeFlags.NumberLike), words: parts.flatMap((part) => (part.isStringLiteral() ? [part.value] : [])) });
    for (const part of parts) {
      if (!(part.flags & ts.TypeFlags.Object)) continue;
      const element = checker.getIndexTypeOfType(part, ts.IndexKind.Number);
      if (element) { visit(element, `${path}[]`, [...above, type]); continue; }
      for (const property of checker.getPropertiesOfType(part)) visit(checker.getTypeOfSymbol(property), path ? `${path}.${property.name}` : property.name, [...above, type]);
    }
  };
  visit(checker.getDeclaredTypeOfSymbol(symbol), "", []);
  return found;
}

// core/src/world/bonds.rs: MoodName and AffectionStep, and the fields that hold them.
const STATE_FIELD = /mood|affection|bond|closeness|intimacy|feeling|emotion|energy|strength/i;
const STATE_WORDS = ["annoyed", "hurt", "lonely", "glad", "flustered", "distant", "guarded", "steady", "warm", "close"];

test("the agent's own payloads hold one number, the time of its last message", () => {
  const numbers = ["AgentCard", "AgentSettings"].flatMap((name) => fieldsOf(name).filter((field) => field.numeric).map((field) => `${name}.${field.path}`));
  expect(numbers).toEqual(["AgentCard.last_message_at"]);
});

test.each(["AgentCard", "AgentSettings", "GoalItem", "Automation"])("%s names no agent state", (name) => {
  const fields = fieldsOf(name);
  expect(fields.length).toBeGreaterThan(3);
  expect(fields.filter((field) => STATE_FIELD.test(field.path) || field.words.some((word) => STATE_WORDS.includes(word)))).toEqual([]);
});
