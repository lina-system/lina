import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

// docs/design/tokens.json is the one source for the values the app adopts (lina#885, lina#888). Each row names the app's
// custom property and the JSON value it takes; the block between the markers in tokens.css is written from this table, so
// a design change is one edit to the JSON and `--check` fails when the stylesheet no longer matches it.
export const ROLES = [
  ["nav-width", "layoutTrial.nav-width"],
  ["control-gap", "space.stack-gap"],
  ["compact-gap", "space.compact-gap"],
  ["list-start", "space.list-start"],
  ["heading-before", "space.heading-before"],
  ["heading-after", "space.heading-after"],
  ["soft", "light.accent-soft"],
  ["hover", "light.hover-bg"],
  ["font-sans", "type.font"],
  ["font-display", "type.display-font"],
  ["font-mono", "type.mono-font"],
  ...["meta", "sub", "label", "body", "title"].flatMap((role) => [
    [`t-${role}`, `type.desktop.${role}.size`],
    [`lh-${role}`, `type.desktop.${role}.line`],
    [`phone-t-${role}`, `type.phone.${role}.size`],
    [`phone-lh-${role}`, `type.phone.${role}.line`],
  ]),
  ["w-regular", "type.body-weight"],
  ["w-row", "type.row-weight"],
  ["w-strong", "type.heading-weight"],
  ["w-title", "type.title-weight"],
  ["t-large-title", "type.large-title"],
  ...["sm", "lg"].flatMap((step) => [
    [`t-display-${step}`, `type.display.${step}.size`],
    [`lh-display-${step}`, `type.display.${step}.line`],
  ]),
  ["ls-small", "type.small-tracking"],
  ["ls-label", "type.tracking"],
  ["ls-body", "type.tracking"],
  ["ls-title", "type.heading-tracking"],
  ["label", "light.text"],
  ["label-2", "light.muted"],
  ["bg", "light.surface"],
  ["bg-2", "light.canvas"],
  ["raised", "light.raised"],
  ["talk-ground", "light.talk-ground"],
  ["talk-bubble", "light.talk-bubble"],
  ["talk-raised", "light.talk-raised"],
  ["talk-card-shadow", "light.talk-card-shadow"],
  ["talk-composer-shadow", "light.talk-composer-shadow"],
  ["separator", "light.divider"],
  ["flat-select", "light.flat-select"],
  ["card-raised", "light.card-raised"],
  ["card-shadow", "light.card-shadow"],
  ["flat-ink", "light.flat-ink"],
  ["flat-rule", "light.flat-rule"],
  ["edge", "light.edge"],
  ["frame-shadow", "light.frame-shadow"],
  ["pane-divider-opacity", "shape.pane-divider-opacity"],
  ["accent", "light.accent"],
  ["accent-fill", "light.accent-fill"],
  ["on-accent", "light.on-accent"],
  ["placeholder", "light.placeholder"],
  ["field-line", "light.field-line"],
  ["ring", "light.ring"],
  ["done", "light.done"],
  ["done-fill", "light.done-fill"],
  ["error-text", "light.error-text"],
  ...["online", "away", "busy", "offline", "warn-soft", "warn-text", "info-soft", "info-text", "danger-soft"].map((role) => [role, `light.${role}`]),
  // State colours keep their hue. As words they take the -text shade, which reaches 4.5:1 on the page, the sidebar and a
  // chip fill in both schemes. --red-fill goes behind white words. --on-fill is those words and an agent mark's letter:
  // white in both schemes, where --on-accent turns dark on the dark scheme's light accent.
  ...["label-3", "fill", "sidebar", "bar", "chat-field", "red", "red-text", "red-fill", "on-fill", "orange", "orange-text", "green", "grey"].map((role) => [role, `light.${role}`]),
  ...["danger", "warning", "done-soft", "done-text", "off", "bubble-mine", "scrim", "toast-bg", "on-toast", "toast-action", "tab-track", "tab-current"].map((role) => [role, `light.${role}`]),
  ...["kind-purple", "kind-purple-soft", "kind-teal"].map((role) => [role, `light.${role}`]),
  // Agent marks: a white letter on each, at least 4.5:1, the same in dark; none reads as the accent, red, orange or the
  // nodes' green: 30 or more CIE76 units and 30 or more degrees of OKLCH hue from each.
  ...[0, 1, 2, 3, 4, 5].map((n) => [`agent-${n}`, `light.agent-${n}`]),
  ["rail-width", "panes.rail"],
  ["list", "panes.list"],
  ["list-narrow", "panes.list-narrow"],
  ["list-beside", "panes.list-beside"],
  ["list-folded", "panes.list-folded"],
  ["side", "panes.side"],
  ["field-line-width", "shape.divider-width"],
  ["tab-underline", "shape.tab-underline"],
  ["icon-stroke", "shape.icon-stroke"],
  ["group-inset", "shape.group-inset"],
  ...["row", "ctl", "block", "box", "bubble", "item", "frame", "menu", "card", "pill"].map((role) => [`r-${role}`, `shape.radius.${role}`]),
  ...["row", "row-dense", "row-tall", "control", "inset", "gap"].map((role) => [role, `size.${role}`]),
  ["ring-width", "interaction.ring-width"],
  ["ring-offset", "interaction.ring-offset"],
  ["focus-inner", "interaction.focus-inner"],
  ["touch-min", "interaction.touch-min"],
  ["motion-duration", "interaction.duration"],
  ["motion-enter-duration", "interaction.enter-duration"],
  ["motion-easing", "interaction.easing"],
  ["motion-reduced", "reducedMotion.duration"],
];

export const BEGIN = "  /* BEGIN tokens.json: written by `node scripts/design-tokens.mjs` from docs/design/tokens.json; edit the JSON. */";
export const END = "  /* END tokens.json */";

// The dark values are written once, under the system's scheme. The profile menu can choose dark on a light system, so
// the same values are written again under the root's data-theme, between these markers.
const SYSTEM_DARK = /@media \(prefers-color-scheme: dark\) \{\n  :root:not\(\[data-theme="light"\]\) \{\n([\s\S]*?)\n  \}\n\}/;
const DARK_BEGIN = "    /* BEGIN dark tokens.json */", DARK_END = "    /* END dark tokens.json */";
export const CHOSEN_BEGIN = "/* BEGIN chosen dark: written by `node scripts/design-tokens.mjs` from the system's dark block above; edit that one. */";
export const CHOSEN_END = "/* END chosen dark */";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const JSON_PATH = path.join(root, "..", "docs", "design", "tokens.json");
export const CSS_PATH = path.join(root, "web", "src", "design", "tokens.css");

const prototype = path.join(path.dirname(JSON_PATH), "prototype", "tokens.css");

function pick(tokens, at) {
  const value = at.split(".").reduce((node, key) => node?.[key], tokens);
  if (typeof value !== "string" && typeof value !== "number") throw new Error(`tokens.json has no value at ${at}`);
  return String(value);
}

export function block(tokens) {
  return [BEGIN, ...ROLES.map(([name, at]) => `  --${name}: ${pick(tokens, at)}; /* ${at} */`), END].join("\n");
}

function region(css, begin = BEGIN, end = END) {
  const start = css.indexOf(begin);
  const stop = css.indexOf(end, start);
  if (start < 0 || stop < 0) throw new Error(`tokens.css is missing the markers ${begin} and ${end}`);
  return { start, end: stop + end.length };
}

function chosenDark(css) {
  const values = css.match(SYSTEM_DARK)?.[1];
  if (values === undefined) throw new Error("tokens.css is missing the system's dark block");
  return [CHOSEN_BEGIN, ':root[data-theme="dark"] {', values.replace(/^ {2}/gm, ""), "}", CHOSEN_END].join("\n");
}

/** The stylesheet with its generated blocks rewritten: the JSON's values from `tokens`, the chosen dark from the system's. */
export function render(tokens, css) {
  const json = region(css);
  const light = css.slice(0, json.start) + block(tokens) + css.slice(json.end);
  const dark = region(light, DARK_BEGIN, DARK_END);
  // A dark value has the key of the light value it replaces, so both schemes set the same custom property.
  const property = new Map(ROLES.map(([name, at]) => [at, name]));
  const values = Object.entries(tokens.dark).map(([key, value]) => {
    const name = property.get(`light.${key}`) ?? property.get(`interaction.${key}`);
    if (!name) throw new Error(`dark.${key} replaces no light value the stylesheet takes`);
    return `    --${name}: ${value};`;
  });
  const system = light.slice(0, dark.start) + [DARK_BEGIN, ...values, DARK_END].join("\n") + light.slice(dark.end);
  const chosen = region(system, CHOSEN_BEGIN, CHOSEN_END);
  return system.slice(0, chosen.start) + chosenDark(system) + system.slice(chosen.end);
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
