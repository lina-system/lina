#!/usr/bin/env node
// Check that a reorder kept the same multiset of non-blank lines and mirrors preserve the after sequence.
// Usage: node same-set.mjs <before-file> <after-file> [--mirror <file>]... [--json]
// Exit codes: 0 pass; 1 sets differ or mirror diverges; 2 usage or unreadable input.
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node same-set.mjs <before-file> <after-file> [--mirror <file>]... [--json]';
export class InputError extends Error {}
export const items = (text) => text.split(/\r?\n/).map((l) => l.trimEnd()).filter((l) => l.trim() !== '');

const surplus = (a, b) => {
  const left = new Map();
  for (const item of b) left.set(item, (left.get(item) ?? 0) + 1);
  return a.filter((item) => { const n = left.get(item) ?? 0; if (n > 0) { left.set(item, n - 1); return false; } return true; });
};

export function compareSets(before, after) {
  const removed = surplus(before, after), added = surplus(after, before), changed = [], paired = Math.min(removed.length, added.length);
  for (let i = 0; i < paired; i++) changed.push({ before: removed[i], after: added[i] });
  return { removed: removed.slice(paired), added: added.slice(paired), changed, same: !removed.length && !added.length };
}

export function compareMirror(after, mirror) {
  const inMirror = new Set(mirror), inAfter = new Set(after), want = after.filter((i) => inMirror.has(i)), got = mirror.filter((i) => inAfter.has(i));
  for (let i = 0; i < Math.max(want.length, got.length); i++) if (want[i] !== got[i]) return { ordered: false, position: i + 1, expected: want[i] ?? null, found: got[i] ?? null };
  return { ordered: true };
}

const read = (path) => { if (!existsSync(path)) throw new InputError('no such file: ' + path); return items(readFileSync(path, 'utf8')); };
export function check(beforePath, afterPath, mirrorPaths) {
  const before = read(beforePath), after = read(afterPath), sets = compareSets(before, after), mirrors = mirrorPaths.map((file) => ({ file, ...compareMirror(after, read(file)) }));
  return { items: after.length, ...sets, mirrors, ok: sets.same && mirrors.every((m) => m.ordered) };
}

export const format = (result) => [
  ...result.changed.map((c) => 'changed: ' + c.before + '  =>  ' + c.after), ...result.removed.map((r) => 'removed: ' + r), ...result.added.map((a) => 'added: ' + a),
  ...result.mirrors.filter((m) => !m.ordered).map((m) => 'mirror ' + m.file + ' diverges at shared item ' + m.position + ': expected ' + m.expected + ', found ' + m.found),
  result.ok ? 'same set of ' + result.items + ' item(s); ' + result.mirrors.length + ' mirror(s) in order' : 'FAIL',
].join('\n');

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { json: { type: 'boolean' }, mirror: { type: 'string', multiple: true }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  if (positionals.length !== 2) { console.error('name exactly one before file and one after file\n' + USAGE); return 2; }
  try { const result = check(positionals[0], positionals[1], values.mirror ?? []); console.log(values.json ? JSON.stringify(result) : format(result)); return result.ok ? 0 : 1; }
  catch (error) { if (error instanceof InputError) { console.error('same-set: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
