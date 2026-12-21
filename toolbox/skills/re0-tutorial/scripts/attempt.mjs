#!/usr/bin/env node
// Compute resume state of a tutorial exercise from skill-folder digests and attempt records.
// Usage: node attempt.mjs --exercise <id> --skills <folders...> [--version <current>] [--dir <tutorial dir>] [--json]
// Exit codes: 0 fresh/match/version-only; 3 content-difference/stale; 4 unreadable; 2 usage error.
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, realpathSync, statSync } from 'node:fs';
import { basename, dirname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node attempt.mjs --exercise <id> --skills <folders...> [--version <current>] [--dir <tutorial dir>] [--json]';
export class InputError extends Error {}
export class DigestError extends Error {}

const SKIP_DIRS = new Set(['.git', 'node_modules']), RECORD = /^(.+)-(\d+)\.local\.md$/, toPosix = (p) => p.split(sep).join('/');
function filesUnder(dir, base = dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) { if (!SKIP_DIRS.has(entry.name)) filesUnder(full, base, out); } else if (entry.isFile()) out.push(toPosix(full.slice(base.length + 1)));
  }
  return out;
}

export function digestFolder(folder) {
  try {
    if (!statSync(folder).isDirectory()) throw new Error('not a folder');
    const hash = createHash('sha256');
    for (const file of filesUnder(folder).sort()) { hash.update(file + '\0'); hash.update(readFileSync(join(folder, file), 'utf8').replace(/\r\n/g, '\n') + '\0'); }
    return hash.digest('hex');
  } catch (error) { throw new DigestError('cannot digest ' + folder + ': ' + error.message); }
}

export function digestSet(folders) {
  const entries = folders.map((f) => ({ name: basename(resolve(f)), digest: digestFolder(f) })).sort((a, b) => (a.name < b.name ? -1 : 1));
  const hash = createHash('sha256'); for (const e of entries) hash.update(e.name + ':' + e.digest + '\n');
  return { names: entries.map((e) => e.name), digest: hash.digest('hex') };
}

const field = (text, key) => { const m = new RegExp('^[\\s>*-]*\\**' + key + '\\**\\s*:\\s*(.+)$', 'im').exec(text); return m ? m[1].replace(/[`*]/g, '').trim() : null; };

export function readRecords(dir) {
  if (!existsSync(dir)) return [];
  const records = [];
  for (const name of readdirSync(dir)) {
    const match = RECORD.exec(name); if (!match) continue;
    const text = readFileSync(join(dir, name), 'utf8'), skills = field(text, 'skills');
    records.push({ file: name, version: match[1], attempt: Number(match[2]), recordedVersion: field(text, 'version'), digest: field(text, 'skill-set digest'), skills: skills ? skills.split(/[,\s]+/).filter(Boolean) : null });
  }
  return records.sort((a, b) => a.attempt - b.attempt);
}

export function packageVersion(from) {
  for (let dir = resolve(from); ; dir = dirname(dir)) {
    const file = join(dir, 'package.json');
    if (existsSync(file)) return JSON.parse(readFileSync(file, 'utf8')).version ?? null;
    if (dirname(dir) === dir) return null;
  }
}

export function status({ records, current, version }) {
  if (!records.length) return 'fresh';
  const latest = records.at(-1);
  if (!latest.digest || current.error) return 'unreadable';
  const recordedVersion = latest.recordedVersion ?? latest.version;
  if (latest.skills && latest.skills.some((n) => !current.names.includes(n))) return 'stale';
  if (latest.digest !== current.digest) return 'content-difference';
  return recordedVersion === version ? 'match' : 'version-only';
}

export function resume({ exercise, skills, version, dir }) {
  const folder = join(dir, exercise), records = readRecords(folder); let current;
  try { current = digestSet(skills); } catch (e) { if (!(e instanceof DigestError)) throw e; current = { error: e.message, names: skills.map((s) => basename(resolve(s))), digest: null }; }
  const state = status({ records, current, version }), latest = records.at(-1) ?? null, next = Math.max(0, ...records.map((r) => r.attempt)) + 1;
  return {
    exercise, version, status: state, currentDigest: current.digest, ...(current.error ? { digestError: current.error } : {}),
    latest: latest && { file: toPosix(join(folder, latest.file)), version: latest.recordedVersion ?? latest.version, attempt: latest.attempt, digest: latest.digest },
    nextPath: toPosix(join(folder, version + '-' + next + '.local.md')),
  };
}

export function format(result) {
  const out = ['status: ' + result.status, 'exercise: ' + result.exercise, 'current version: ' + result.version, 'current digest: ' + (result.currentDigest ?? 'unreadable')];
  if (result.digestError) out.push('digest error: ' + result.digestError);
  out.push(result.latest ? 'latest record: ' + result.latest.file + ' (version ' + result.latest.version + ', attempt ' + result.latest.attempt + ')' : 'latest record: none', 'next path: ' + result.nextPath);
  return out.join('\n');
}

const EXIT = { fresh: 0, match: 0, 'version-only': 0, 'content-difference': 3, stale: 3, unreadable: 4 };
export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { exercise: { type: 'string' }, skills: { type: 'string', multiple: true }, version: { type: 'string' }, dir: { type: 'string' }, json: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  const version = values.version ?? packageVersion(process.cwd()), skills = [...(values.skills ?? []), ...positionals];
  if (!values.exercise || !skills.length || !version) { console.error('name --exercise and --skills, and give --version when no package.json is above the working directory\n' + USAGE); return 2; }
  if (!/^[\w.-]+$/.test(values.exercise)) { console.error('the exercise id may hold only letters, digits, dot, dash and underscore\n' + USAGE); return 2; }
  const result = resume({ exercise: values.exercise, skills, version, dir: resolve(values.dir ?? '.re0/tutorial') });
  console.log(values.json ? JSON.stringify(result) : format(result));
  return EXIT[result.status];
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
