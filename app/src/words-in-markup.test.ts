import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import ts from "typescript";
import { expect, test } from "vitest";

// lina#77: a screen's text comes from the word table (words.ts), never from the component that draws it. words.test.ts
// reads the table; this reads the components.

const SRC = import.meta.dirname;

/** Props whose value a person reads or hears. */
const TEXT_PROPS = new Set(["aria-label", "aria-description", "aria-placeholder", "aria-roledescription", "aria-valuetext", "alt", "label", "placeholder", "title"]);

const LETTER = /\p{L}/u;
const HANGUL = /[\u3131-\u318e\uac00-\ud7a3]/;

/** Text a component may hold itself: none today. A line here is `<file>: <text>`, with why it is not a word. */
const ALLOWED = new Set<string>([]);

function components(folder: string): string[] {
  return readdirSync(folder, { withFileTypes: true }).flatMap((entry) => {
    const path = join(folder, entry.name);
    if (entry.isDirectory()) return components(path);
    return entry.name.endsWith(".tsx") && !entry.name.endsWith(".test.tsx") ? [path] : [];
  });
}

/** The screen text written in a component's source: text between tags, a literal a text prop or a child in braces holds, and any Korean literal. */
function written(file: string, source: string): string[] {
  const found: string[] = [];
  const tree = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const add = (node: ts.Node, text: string) => {
    const line = `${file}:${tree.getLineAndCharacterOfPosition(node.getStart(tree)).line + 1}: ${text.trim().replace(/\s+/g, " ")}`;
    if (!ALLOWED.has(`${file}: ${text.trim()}`)) found.push(line);
  };
  const literal = (node: ts.Node): string | null => (ts.isStringLiteralLike(node) ? node.text : ts.isTemplateExpression(node) ? [node.head, ...node.templateSpans.map((span) => span.literal)].map((part) => part.text).join(" ") : null);
  /** The literals a prop's value can come to: through brackets, either side of a choice or a join, and a template's parts. */
  const reached = (node: ts.Node): ts.Node[] => {
    if (ts.isStringLiteralLike(node)) return [node];
    if (ts.isTemplateExpression(node)) return [node, ...node.templateSpans.flatMap((span) => reached(span.expression))];
    if (ts.isParenthesizedExpression(node) || ts.isAsExpression(node) || ts.isSatisfiesExpression(node) || ts.isNonNullExpression(node)) return reached(node.expression);
    if (ts.isConditionalExpression(node)) return [...reached(node.whenTrue), ...reached(node.whenFalse)];
    if (ts.isBinaryExpression(node)) {
      // A join or a fallback gives either side; `&&` gives its right side; a comparison gives no text.
      const sign = node.operatorToken.kind;
      if (sign === ts.SyntaxKind.AmpersandAmpersandToken) return reached(node.right);
      if (sign === ts.SyntaxKind.PlusToken || sign === ts.SyntaxKind.BarBarToken || sign === ts.SyntaxKind.QuestionQuestionToken) return [...reached(node.left), ...reached(node.right)];
      return [];
    }
    return [];
  };
  const visit = (node: ts.Node): void => {
    if (ts.isJsxText(node)) {
      if (LETTER.test(node.text)) add(node, node.text);
    } else if ((ts.isJsxAttribute(node) && TEXT_PROPS.has(node.name.getText(tree)) && node.initializer) || (ts.isJsxExpression(node) && (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent)))) {
      const held = ts.isJsxAttribute(node) ? node.initializer! : node;
      const value = ts.isJsxExpression(held) ? held.expression : held;
      // A Korean literal is found below wherever it stands; here, the other text a text prop or a child in braces holds.
      // A literal that reaches the screen through a name is not followed.
      for (const each of value ? reached(value) : []) {
        const text = literal(each)!;
        if (LETTER.test(text) && !HANGUL.test(text)) add(each, text);
      }
    } else {
      const text = literal(node);
      if (text !== null && HANGUL.test(text)) add(node, text);
    }
    ts.forEachChild(node, visit);
  };
  visit(tree);
  return found;
}

test("the parser finds text between tags, a text prop's literal and a Korean literal, and passes words from the table", () => {
  const source = [
    "const kind = { bar: \"막대\" };",
    "export const A = () => <p>저장했습니다</p>;",
    "export const B = () => <button aria-label=\"Close\" title={`닫기 ${kind.bar}`}>×</button>;",
    "export const C = () => <p class=\"note\" data-testid=\"saved\">{W.saved} · 3 − 1</p>;",
    "export const D = () => <button aria-label={open ? \"닫기\" : (\"Open\")} title={(\"열기\")} placeholder={W.find(\"id\") ?? `Find ${count}`} />;",
    "export const E = () => <><p>{\"Save\"}{\" \"}{count}</p><p>{open ? \"Close\" : \"Open\"}</p>{kind === \"goal\" && <a>{W.goal}</a>}</>;",
  ].join("\n");
  expect(written("sample.tsx", source)).toEqual([
    "sample.tsx:1: 막대",
    "sample.tsx:2: 저장했습니다",
    "sample.tsx:3: Close",
    "sample.tsx:3: 닫기",
    "sample.tsx:5: Open",
    "sample.tsx:5: 닫기",
    "sample.tsx:5: 열기",
    "sample.tsx:5: Find",
    "sample.tsx:6: Save",
    "sample.tsx:6: Close",
    "sample.tsx:6: Open",
  ]);
});

test("no component holds screen text of its own", () => {
  const files = components(SRC);
  expect(files.length).toBeGreaterThan(30);
  expect(files.flatMap((path) => written(relative(SRC, path), readFileSync(path, "utf8")))).toEqual([]);
});
