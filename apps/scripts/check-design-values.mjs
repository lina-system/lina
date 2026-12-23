import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";
import * as ts from "typescript/ast";
import { API } from "typescript/sync";

// Colours and type families belong in web/src/design/tokens.css (lina#888). This check lists every colour or font-family
// literal written elsewhere that web/src/design/value-exceptions.json does not name, every exception the code no longer has,
// and every var(--name) that no stylesheet or script defines.
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const TOKENS = "web/src/design/tokens.css";
export const EXCEPTIONS = "web/src/design/value-exceptions.json";
const SKIP = /(^|\/)(api|fixtures)\/|\.test\.tsx?$|\.d\.ts$|^web\/src\/test-setup\.ts$/;

const COLOUR = /#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\([^()]*\)|(?<![-\w])(?:white|black|gray|grey)\b/gi;

const FAMILY = /\b(?:sans-serif|serif|monospace|system-ui|ui-monospace|ui-sans-serif|ui-serif)\b/i;

function walk(dir) {
  return readdirSync(path.join(root, dir), { withFileTypes: true }).flatMap((entry) => {
    const rel = `${dir}/${entry.name}`;
    if (entry.isDirectory()) return walk(rel);
    return /\.(css|tsx?)$/.test(entry.name) && !SKIP.test(rel) ? [rel] : [];
  });
}

/** CSS without comments and without the insides of url(), whose SVG strokes cannot read a custom property. */
function cssBody(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, "").replace(/url\((["'])[\s\S]*?\1\)/g, "url()");
}

const parser = new API();

/** The string and template text of a script, the only place a literal colour can reach the page. */
function scriptStrings(text, file) {
  using parsed = parser.createSourceFile(file, text, { scriptKind: file.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS });
  const found = [];
  const visit = (node) => {
    if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node) || ts.isTemplateHead(node) || ts.isTemplateMiddle(node) || ts.isTemplateTail(node)) found.push(node.text);
    node.forEachChild(visit);
  };
  visit(parsed.sourceFile);
  return found.join("\n");
}

/** Every literal a file writes: `colour` values and `font` families that are not a var(). */
export function literals(file, text) {
  if (file.endsWith(".css")) {
    const body = cssBody(text);
    const values = [...body.matchAll(/([a-z-]+)\s*:\s*([^;{}]+)/gi)];
    return values.flatMap(([, property, value]) => {
      // A custom property outside tokens.css is a literal too: `--local: #123456` would otherwise hide a colour or a font.
      if (property.startsWith("--") && FAMILY.test(value)) return [value.trim()];
      if (property === "font-family") return /^(var\(|inherit$)/.test(value.trim()) ? [] : [value.trim()];
      return [...value.matchAll(COLOUR)].map((m) => m[0]);
    });
  }
  return [...scriptStrings(text, file).matchAll(/#[0-9a-f]{6}\b|#[0-9a-f]{3}\b(?![0-9a-z])|\brgba?\([^()]*\)/gi)].map((m) => m[0]);
}

function defined(sources) {
  const names = new Set();
  for (const [file, text] of sources) {
    // A stylesheet declares `--name:`; a script names the property as a whole string (setProperty, a style key).
    const pattern = file.endsWith(".css") ? /(?:^|[\s{;])--([a-z0-9-]+)\s*:/gm : /^--([a-z0-9-]+)$/gm;
    for (const m of (file.endsWith(".css") ? cssBody(text) : scriptStrings(text, file)).matchAll(pattern)) names.add(m[1]);
  }
  return names;
}

function used(file, text) {
  const body = file.endsWith(".css") ? cssBody(text) : scriptStrings(text, file);
  return [...body.matchAll(/var\(\s*--([a-z0-9-]+)/gi)].map((m) => m[1]);
}

/** `sources` maps a path under apps/ to its text; `exceptions` lists { file, value, count, reason }. */
export function findings(sources, exceptions) {
  const out = [];
  const allowed = new Map(exceptions.map((e) => [`${e.file} ${e.value}`, e]));
  const seen = new Map();
  for (const [file, text] of sources) {
    if (file === TOKENS) continue;
    for (const value of literals(file, text)) seen.set(`${file} ${value}`, (seen.get(`${file} ${value}`) ?? 0) + 1);
  }
  for (const [key, count] of seen) {
    const rule = allowed.get(key);
    if (!rule) out.push(`${key}: a literal outside ${TOKENS}; use a token or name it in ${EXCEPTIONS} with its reason`);
    else if (count > rule.count) out.push(`${key}: written ${count} times, ${EXCEPTIONS} allows ${rule.count}`);
  }
  for (const rule of exceptions) {
    if (!rule.reason?.trim()) out.push(`${rule.file} ${rule.value}: the exception gives no reason`);
    const count = seen.get(`${rule.file} ${rule.value}`) ?? 0;
    if (count < rule.count) out.push(`${rule.file} ${rule.value}: ${EXCEPTIONS} allows ${rule.count}, the code has ${count}; lower or remove it`);
  }
  const names = defined(sources);
  // A template such as `var(--agent-${n})` leaves a prefix ending in a hyphen: some defined name must start with it.
  const known = (name) => names.has(name) || (name.endsWith("-") && [...names].some((n) => n.startsWith(name)));
  for (const [file, text] of sources) for (const name of new Set(used(file, text))) if (!known(name)) out.push(`${file}: var(--${name}) is defined nowhere`);
  return out;
}

export function readApp() {
  const files = ["web/src", "client/src", "glasses/src"].flatMap((dir) => walk(dir)).sort();
  return new Map(files.map((file) => [file, readFileSync(path.join(root, file), "utf8")]));
}

export function readExceptions() {
  return JSON.parse(readFileSync(path.join(root, EXCEPTIONS), "utf8"));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const sources = readApp();
  if (process.argv.includes("--inventory")) {
    // How each file's values follow the tokens: var() references against literal colours, sizes and radii.
    const rows = [...sources].map(([file, text]) => {
      const body = file.endsWith(".css") ? cssBody(text) : scriptStrings(text, file);
      return [file, used(file, text).length, file === TOKENS ? 0 : literals(file, text).length, (body.match(/\b\d+(?:\.\d+)?px\b/g) ?? []).length, (body.match(/border-radius:\s*(?!var\()[^;]+/g) ?? []).length];
    }).filter(([, refs, colours, px, radii]) => refs + colours + px + radii > 0);
    console.log(["file\tvar()\tliteral colours and fonts\tpx\tliteral radii", ...rows.map((r) => r.join("\t"))].join("\n"));
  } else {
    const found = findings(sources, readExceptions());
    if (found.length) {
      console.error(found.join("\n"));
      process.exit(1);
    }
    console.log(`design values: ${sources.size} files hold no literal colour or font outside ${TOKENS} and its exceptions, and every var() is defined`);
  }
}
