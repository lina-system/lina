// @vitest-environment node
import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import { over, ratio } from "../.agents/skills/verify-lina-app/scripts/contrast.mjs";
import { CSS_PATH, JSON_PATH, drift, render } from "./design-tokens.mjs";
import { findings, readApp, readExceptions } from "./check-design-values.mjs";

const tokens = JSON.parse(readFileSync(JSON_PATH, "utf8"));
const css = readFileSync(CSS_PATH, "utf8");

describe("tokens.css follows docs/design/tokens.json (lina#888)", () => {
  test("the stylesheet holds exactly the values the JSON gives", () => {
    expect(drift(tokens, css)).toEqual([]);
    expect(render(tokens, css)).toBe(css);
  });

  test("changing one value in the JSON fails the comparison until the stylesheet is regenerated", () => {
    const changed = structuredClone(tokens);
    changed.light.accent = "#1f4f9f";
    expect(drift(changed, css)).toEqual([`--accent: tokens.css has ${tokens.light.accent}, light.accent is #1f4f9f`]);
    expect(drift(changed, render(changed, css))).toEqual([]);
  });

  test("a hand edit inside the generated block fails the comparison", () => {
    expect(drift(tokens, css.replace(`--ring: ${tokens.light.ring};`, "--ring: #2f8a78;"))).toEqual([`--ring: tokens.css has #2f8a78, light.ring is ${tokens.light.ring}`]);
  });
});

describe("the interface carries the brand colours (lina#3185)", () => {
  test("each role that a brand colour stands for holds that colour", () => {
    const { brand, light, dark } = tokens;
    expect({ text: light.text, muted: light.muted, divider: light.divider, surface: light.surface, sidebar: light.sidebar, accent: light.accent, action: light["accent-fill"], darkPage: dark.surface })
      .toEqual({ text: brand.ink, muted: brand.muted, divider: brand.line, surface: brand.paper, sidebar: brand.mist, accent: brand.cobalt, action: brand.cobalt, darkPage: brand.night });
  });

  test("a dark value reaches the custom property of its light value, and one with no light value fails", () => {
    const changed = structuredClone(tokens);
    changed.dark.text = "#fafafa";
    expect(render(changed, css).match(/--label: #fafafa;/g)).toHaveLength(2);
    changed.dark.txet = "#fafafa";
    expect(() => render(changed, css)).toThrow("dark.txet");
  });
});

describe("colour and font literals stay in tokens.css", () => {
  test("the app writes none outside the named exceptions, and every var() is defined", () => {
    expect(findings(readApp(), readExceptions())).toEqual([]);
  });

  test("screen styles take nonzero corner radii from the shared radius tokens", () => {
    for (const [file, text] of readApp()) {
      if (!file.startsWith("web/src/screens/") || !file.endsWith(".css")) continue;
      for (const [, value] of text.matchAll(/\bborder(?:-[a-z]+-[a-z]+)?-radius\s*:\s*([^;}]+)/gi)) {
        expect(value.trim(), file).toMatch(/^(?:0|var\(--r-[a-z-]+\))$/);
      }
    }
  });

  test("a new literal, an undefined var(), a stale exception and one without a reason each fail", () => {
    const sources = new Map([
      ["web/src/design/tokens.css", ":root { --bg: #ffffff; }"],
      ["web/src/a.css", ".a { background: var(--bg); color: #123456; border-color: var(--bgg); }"],
      ["web/src/b.tsx", 'const style = { "--dot": "red" }; export const B = () => <p style={{ color: "rgb(1, 2, 3)" }} />;'],
    ]);
    const exceptions = [
      { file: "web/src/b.tsx", value: "rgb(1, 2, 3)", count: 1, reason: "" },
      { file: "web/src/a.css", value: "white", count: 1, reason: "gone" },
    ];
    expect(findings(sources, exceptions)).toEqual([
      "web/src/a.css #123456: a literal outside web/src/design/tokens.css; use a token or name it in web/src/design/value-exceptions.json with its reason",
      "web/src/b.tsx rgb(1, 2, 3): the exception gives no reason",
      "web/src/a.css white: web/src/design/value-exceptions.json allows 1, the code has 0; lower or remove it",
      "web/src/a.css: var(--bgg) is defined nowhere",
    ]);
  });

  test("a colour or font hidden in a custom property outside tokens.css fails", () => {
    const sources = new Map([
      ["web/src/design/tokens.css", ":root { --bg: #ffffff; --font-mono: ui-monospace, monospace; }"],
      ["web/src/a.css", ".a { --local-color: #123456; --local-font: Menlo, monospace; --gap-local: 8px; color: var(--local-color); font-family: var(--local-font); background: var(--bg); }"],
    ]);
    expect(findings(sources, [])).toEqual([
      "web/src/a.css #123456: a literal outside web/src/design/tokens.css; use a token or name it in web/src/design/value-exceptions.json with its reason",
      "web/src/a.css Menlo, monospace: a literal outside web/src/design/tokens.css; use a token or name it in web/src/design/value-exceptions.json with its reason",
    ]);
  });
});

// The pairs the app draws, read from tokens.css as the browser resolves them: dark overrides light, and a translucent
// surface sits on the page (white in light, black in dark), as the existing check in web/src/words-ui.test.ts reads them.
type Rgba = [number, number, number, number];
type Scheme = (name: string) => Rgba;

function schemes(text: string): { light: Scheme; dark: Scheme } {
  const [light, dark] = text.split("@media (prefers-color-scheme: dark)");
  const values = (block: string) => new Map([...block.matchAll(/--([a-z0-9-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
  const [lightValues, darkValues] = [values(light), values(dark.split("@media")[0])];
  const colour = (value: string | undefined, name: string): Rgba => {
    const hex = value?.match(/^#([0-9a-f]{6})$/i);
    if (hex) return [0, 2, 4].map((i) => parseInt(hex[1].slice(i, i + 2), 16)).concat(1) as Rgba;
    const rgba = value?.match(/^rgba\(([^)]+)\)$/);
    if (rgba) return rgba[1].split(",").map(Number) as Rgba;
    throw new Error(`--${name} is not a colour: ${value}`);
  };
  return {
    light: (name) => colour(lightValues.get(name), name),
    dark: (name) => colour(darkValues.get(name) ?? lightValues.get(name), name),
  };
}

const PAIRS: [string, string[], number][] = [
  ["label", ["bg", "bg-2", "bubble-mine", "raised"], 4.5],
  ["label-2", ["bg", "bg-2", "raised", "flat-select"], 4.5],
  ["placeholder", ["bg", "raised"], 4.5],
  ["accent", ["bg", "bg-2", "soft", "raised"], 4.5],
  ["flat-ink", ["flat-select"], 4.5],
  ["on-accent", ["accent-fill"], 4.5],
  ["on-fill", ["done-fill"], 3], // White check on finished work
  ["done-fill", ["bg", "bg-2", "raised", "card-raised", "talk-ground"], 3],
  ["done", ["bg", "bg-2", "raised", "card-raised", "talk-ground"], 3],
  ["accent-fill", ["bg", "bg-2", "raised"], 3],
  ["on-fill", ["red-fill", "agent-0", "agent-1", "agent-2", "agent-3", "agent-4", "agent-5"], 4.5],
  ["error-text", ["bg", "bg-2"], 4.5],
  ["red-text", ["bg", "bg-2", "sidebar", "fill"], 4.5],
  ["orange-text", ["bg", "bg-2", "sidebar", "fill"], 4.5],
  ["on-toast", ["toast-bg"], 4.5],
  ["toast-action", ["toast-bg"], 4.5],
  ["danger", ["bg", "bg-2", "danger-soft"], 4.5],
  ["warning", ["bg", "bg-2", "warn-soft"], 4.5],
  ["done-text", ["bg", "bg-2", "done-soft"], 4.5],
  ["kind-purple", ["bg", "bg-2", "kind-purple-soft"], 4.5],
  ["kind-teal", ["bg", "raised"], 4.5],
  ["placeholder", ["chat-field"], 4.5],
  ["field-line", ["bg", "bg-2"], 3],
  ["ring", ["bg", "bg-2"], 3],
  ["focus-inner", ["accent-fill"], 3],
];

function failing(text: string): string[] {
  const out: string[] = [];
  for (const [scheme, read, page] of [["light", schemes(text).light, [255, 255, 255, 1]], ["dark", schemes(text).dark, [0, 0, 0, 1]]] as const) {
    const ground = (name: string) => over(read(name), name === "fill" ? over(read("bg"), page) : page);
    for (const [fg, backgrounds, minimum] of PAIRS) {
      for (const bg of backgrounds) {
        const surface = ground(bg);
        const value = ratio(over(read(fg), surface), surface);
        if (!(value >= minimum)) out.push(`${scheme} --${fg} on --${bg}: ${value.toFixed(2)}:1, needs ${minimum}:1`);
      }
    }
  }
  return out;
}

describe("contrast of the token pairs in light and dark", () => {
  test("text reaches 4.5:1, field edges and focus reach 3:1", () => {
    expect(failing(css)).toEqual([]);
  });

  test("lightening the placeholder or the field edge fails the check", () => {
    const lighter = css.replace(`--placeholder: ${tokens.light.placeholder};`, "--placeholder: #7f8b87;").replace(`--field-line: ${tokens.light["field-line"]};`, "--field-line: #d1dad6;");
    expect(failing(lighter)).toEqual([
      "light --placeholder on --bg: 3.53:1, needs 4.5:1",
      "light --placeholder on --raised: 3.53:1, needs 4.5:1",
      "light --placeholder on --chat-field: 3.53:1, needs 4.5:1",
      "light --field-line on --bg: 1.43:1, needs 3:1",
      "light --field-line on --bg-2: 1.32:1, needs 3:1",
    ]);
  });
});
