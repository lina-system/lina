/**
 * `bun run gen:compat` — compiles `src/compat/rules/` into
 * `src/compat/rules.json`, the committed compiled form the runtime engine
 * imports. Mirrors the models.json discipline: deterministic output,
 * regenerate + commit together with rule changes.
 */
import * as path from "node:path";
import { compileCompatRules, packCascade } from "./compat-compiler";

const rulesDir = path.join(import.meta.dir, "../src/compat/rules");
const outPath = path.join(import.meta.dir, "../src/compat/rules.json");

const compiled = await compileCompatRules(rulesDir);
const serialized = { ...compiled, cascade: packCascade(compiled.cascade, compiled.files) };
// ASCII only: the packed cascade keeps field names as values, and names read from a file with wider
// characters make every later `JSON.stringify` of a compat record about three times slower.
const text = JSON.stringify(serialized).replace(
	/[^\x00-\x7f]/g,
	char => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`,
);
await Bun.write(outPath, text);
console.log(
	`wrote ${path.relative(process.cwd(), outPath)} (${compiled.cascade.rules.length} rules, ${compiled.taxonomy.classes.length} classes, ${Object.keys(compiled.providers).length} catalog providers, ${compiled.auth.providers.length} auth providers, ${compiled.files.length} files)`,
);
