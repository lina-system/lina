// The core's rerun of the pinned sourcechk check (crates/lina-core/src/goals/kit/research.rs).
// Usage: from a run's result folder, node rerun.mjs <path of check.mjs in the core's skill copy> <result artifact>...
// It calls the check with no arguments and gives it the core's read path: the copy of each source the run kept in
// the result folder, named by the source's "capture". It opens no address, so the same files give the same result.
import { readFileSync, realpathSync, statSync } from 'node:fs';
import { extname, isAbsolute, join, sep } from 'node:path';
import { pathToFileURL } from 'node:url';

const TYPES = new Map([
  ['.html', 'text/html'], ['.htm', 'text/html'], ['.txt', 'text/plain'], ['.md', 'text/markdown'],
  ['.csv', 'text/csv'], ['.json', 'application/json'],
]);
const TWO = Symbol('two copies');
const root = realpathSync(process.cwd());
const [script, ...artifacts] = process.argv.slice(2);
// The report and the sources file are the run's own words, never a copy of a source: a claim must not verify itself.
const own = new Set(artifacts.map((name) => {
  try { return realpathSync(join(root, name)); } catch { return null; }
}));

// Each address the sources file names, with the copy it names for it. The check parses the file itself and calls a
// file it cannot read invalid, so a file that does not parse here only leaves every source without a copy.
function copies() {
  const named = new Map();
  let raw;
  try {
    raw = JSON.parse(readFileSync(join(root, 'sources.json'), 'utf8'));
  } catch {
    return named;
  }
  for (const s of Array.isArray(raw?.sources) ? raw.sources : []) {
    if (typeof s?.url !== 'string' || !URL.canParse(s.url)) continue;
    const href = new URL(s.url).href;
    const capture = typeof s.capture === 'string' ? s.capture : null;
    named.set(href, named.has(href) && named.get(href) !== capture ? TWO : capture);
  }
  return named;
}

const named = copies();

// A copy is a regular file inside the result folder: a path of plain parts, and no link that leads out of it.
async function read(url) {
  const capture = named.get(url);
  if (capture === TWO) return { outcome: 'failed', reason: 'two sources at this address name different copies' };
  if (typeof capture !== 'string') return { outcome: 'failed', reason: 'the run kept no copy of this source' };
  const plain = (part) => part !== '' && part !== '.' && part !== '..' && !part.includes('\0') && !part.includes('\\');
  if (isAbsolute(capture) || !capture.split('/').every(plain)) {
    return { outcome: 'failed', reason: 'the copy is not a path inside the result folder' };
  }
  let path;
  try {
    path = realpathSync(join(root, capture));
  } catch {
    return { outcome: 'failed', reason: `the copy ${capture} was not uploaded` };
  }
  if (!path.startsWith(root + sep) || !statSync(path).isFile()) {
    return { outcome: 'failed', reason: 'the copy is not a file inside the result folder' };
  }
  if (own.has(path)) return { outcome: 'failed', reason: 'the copy is one of the result\'s own artifacts' };
  const type = TYPES.get(extname(capture).toLowerCase()) ?? 'application/octet-stream';
  return { outcome: 'read', type, body: readFileSync(path, 'utf8'), hops: [] };
}

const { main } = await import(pathToFileURL(script).href);
const { code, out } = await main([], { cwd: root, read });
process.stdout.write(`${JSON.stringify(out)}\n`);
process.exitCode = code;
