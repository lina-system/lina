import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

// docs/design/tokens.json is the one source for the values the app adopts (lina#885, lina#888). Each row names the app's
// custom property and the JSON value it takes; the block between the markers in tokens.css is written from this table, so
// a design change is one edit to the JSON and `--check` fails when the stylesheet no longer matches it.
export const ROLES = [
  ["nav-width", "layoutTrial.nav-width"],
  ["soft", "light.accent-soft"],
  ["hover", "light.hover-bg"],
  ["heading", "type.heading-size"],
  ["label", "light.text"],
  ["label-2", "light.muted"],
  ["bg", "light.surface"],
  ["bg-2", "light.canvas"],
  ["raised", "light.raised"],
  ["separator", "light.divider"],
  ["accent", "light.accent"],
  ["accent-fill", "light.accent-fill"],
  ["on-accent", "light.on-accent"],
  ["placeholder", "light.placeholder"],
  ["field-line", "light.field-line"],
  ["ring", "light.ring"],
  ["error-text", "light.error-text"],
  ["field-line-width", "shape.divider-width"],
  ["ring-width", "interaction.ring-width"],
  ["ring-offset", "interaction.ring-offset"],
  ["focus-inner", "interaction.focus-inner"],
  ["touch-min", "interaction.touch-min"],
  ["motion-duration", "interaction.duration"],
];

export const BEGIN = "  /* BEGIN tokens.json: written by `node scripts/design-tokens.mjs` from docs/design/tokens.json; edit the JSON. */";
export const END = "  /* END tokens.json */";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const JSON_PATH = path.join(root, "..", "docs", "design", "tokens.json");
export const CSS_PATH = path.join(root, "src", "design", "tokens.css");

const prototype = path.join(path.dirname(JSON_PATH), "prototype", "tokens.css");

function pick(tokens, at) {
  const value = at.split(".").reduce((node, key) => node?.[key], tokens);
  if (typeof value !== "string" && typeof value !== "number") throw new Error(`tokens.json has no value at ${at}`);
  return String(value);
}

export function block(tokens) {
  return [BEGIN, ...ROLES.map(([name, at]) => `  --${name}: ${pick(tokens, at)}; /* ${at} */`), END].join("\n");
}

function region(css) {
  const start = css.indexOf(BEGIN);
  const end = css.indexOf(END, start);
  if (start < 0 || end < 0) throw new Error("tokens.css is missing the tokens.json block markers");
  return { start, end: end + END.length };
}

/** The stylesheet with its generated block rewritten from `tokens`. */
export function render(tokens, css) {
  const { start, end } = region(css);
  return css.slice(0, start) + block(tokens) + css.slice(end);
}

/** Each app property whose stylesheet value differs from what the JSON gives it. */
export function drift(tokens, css) {
  const { start, end } = region(css);
  const written = new Map([...css.slice(start, end).matchAll(/--([a-z0-9-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
  return ROLES.flatMap(([name, at]) => {
    const want = pick(tokens, at);
    const have = written.get(name);
    return have === want ? [] : [`--${name}: tokens.css has ${have ?? "nothing"}, ${at} is ${want}`];
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const tokens = JSON.parse(readFileSync(JSON_PATH, "utf8"));
  const css = readFileSync(CSS_PATH, "utf8");
  if (process.argv.includes("--check")) {
    const found = drift(tokens, css);
    if (readFileSync(prototype, "utf8") !== css) found.push("prototype/tokens.css differs from the app stylesheet");
    if (found.length || render(tokens, css) !== css) {
      console.error(["tokens.css does not match docs/design/tokens.json; run `node scripts/design-tokens.mjs`:", ...found].join("\n  "));
      process.exit(1);
    }
    console.log(`tokens.css matches docs/design/tokens.json (${ROLES.length} values)`);
  } else {
    const generated = render(tokens, css);
    writeFileSync(CSS_PATH, generated);
    writeFileSync(prototype, generated);
    console.log(`wrote ${ROLES.length} values into the app and prototype stylesheets`);
  }
}
