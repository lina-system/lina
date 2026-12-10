#!/usr/bin/env node
// Find, replace, or trace needles in a shared tree and its git history; outputs label names, never values.
// Usage: node deid.mjs <scan|apply|history> <root> --needles <file> [--decisions <file>] [--rev <rev>]... [--no-git] [--json]
// Exit codes: 0 clean; 3 hit remains or history carries a needle; 2 usage or broken input.
import { existsSync, readFileSync, readdirSync, realpathSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { join, relative, resolve, sep } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node deid.mjs <scan|apply|history> <root> --needles <file> [--decisions <file>] [--rev <rev>]... [--no-git] [--json]';
const MIN_LENGTH = 3, SKIP_DIRS = new Set(['.git', 'node_modules']), UTF8 = new TextDecoder('utf-8', { fatal: true });
export class InputError extends Error {}
const toPosix = (p) => p.split(sep).join('/'), escapeRegExp = (t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const readJson = (file, what) => { try { return JSON.parse(readFileSync(file, 'utf8')); } catch (e) { throw new InputError(what + ' ' + file + ' is not readable JSON: ' + e.message.split('\n')[0]); } };

export function loadNeedles(file) {
  const rows = readJson(file, 'needle file'), labels = new Set();
  if (!Array.isArray(rows) || !rows.length) throw new InputError('needle file ' + file + ' must be a non-empty JSON array');
  return rows.map((row, i) => {
    if (!row || typeof row.label !== 'string' || !row.label.trim()) throw new InputError('needle ' + (i + 1) + ' has no label');
    if (labels.has(row.label)) throw new InputError('needle ' + (i + 1) + ' repeats the label ' + row.label);
    labels.add(row.label);
    if (typeof row.value !== 'string' || !row.value) throw new InputError('needle ' + row.label + ' has no value');
    if (!row.regex && row.value.trim().length < MIN_LENGTH) throw new InputError('needle ' + row.label + ' is shorter than ' + MIN_LENGTH + ' characters, too short to mean one value; write it as a regex with boundaries');
    let re; try { re = new RegExp(row.regex ? row.value : escapeRegExp(row.value), 'g' + (row.ci ? 'i' : '')); } catch (e) { throw new InputError('needle ' + row.label + ' is not a valid regular expression: ' + e.message); }
    if (re.test('')) throw new InputError('needle ' + row.label + ' matches the empty string');
    return { label: row.label, re };
  });
}

export function matches(needle, text) {
  const found = []; needle.re.lastIndex = 0;
  for (const m of text.matchAll(needle.re)) if (m[0]) found.push({ label: needle.label, start: m.index, end: m.index + m[0].length });
  return found;
}

function globToRegExp(glob) {
  let out = '';
  for (let i = 0; i < glob.length; i++) {
    const c = glob[i];
    if (c === '*' && glob[i + 1] === '*') { const slash = glob[i + 2] === '/'; out += slash ? '(?:.*/)?' : '.*'; i += slash ? 2 : 1; }
    else out += c === '*' ? '[^/]*' : c === '?' ? '[^/]' : escapeRegExp(c);
  }
  return new RegExp('^' + out + (/[*?]/.test(glob) ? '' : '(?:/.*)?') + '$');
}

export function loadDecisions(file, needles) {
  const rows = readJson(file, 'decision file'), labels = new Set(needles.map((n) => n.label));
  if (!Array.isArray(rows)) throw new InputError('decision file ' + file + ' must be a JSON array');
  return rows.map((row, i) => {
    const where = 'decision ' + (i + 1);
    if (!row || !labels.has(row.needle)) throw new InputError(where + ' names ' + JSON.stringify(row && row.needle) + ', which is no needle label');
    const replace = typeof row.replace === 'string', keep = typeof row.keep === 'string' && row.keep.trim() !== '';
    if (replace === keep) throw new InputError(where + ' (' + row.needle + ') needs exactly one of replace or keep, and a keep states its reason');
    if (replace) { const carried = needles.filter((n) => matches(n, row.replace).length).map((n) => n.label); if (carried.length) throw new InputError(where + ' replaces ' + row.needle + ' with text that still carries the needle ' + carried.join(', ')); }
    if (row.paths !== undefined && (!Array.isArray(row.paths) || !row.paths.every((p) => typeof p === 'string' && p))) throw new InputError(where + ' paths must be an array of globs');
    return { needle: row.needle, replace: replace ? row.replace : null, keep: keep ? row.keep : null, paths: row.paths ? row.paths.map(globToRegExp) : null };
  });
}

export const decide = (decisions, label, file) => decisions.find((d) => d.needle === label && (!d.paths || d.paths.some((re) => re.test(file)))) || null;
const git = (root, args) => { const r = spawnSync('git', ['-C', root, '-c', 'core.quotePath=false', ...args], { maxBuffer: 1 << 30 }); if (r.error) throw r.error; return { status: r.status, stdout: r.stdout, stderr: r.stderr.toString() }; };
const walk = (root, dir, files) => { for (const e of readdirSync(dir, { withFileTypes: true })) { const full = join(dir, e.name); if (e.isDirectory()) { if (!SKIP_DIRS.has(e.name)) walk(root, full, files); } else if (e.isFile()) files.push(toPosix(relative(root, full))); } };

export function listFiles(root, { useGit = true, exclude = [] } = {}) {
  let files;
  if (useGit && git(root, ['rev-parse', '--is-inside-work-tree']).stdout.toString().trim() === 'true') {
    const run = git(root, ['ls-files', '-z', '--cached', '--others', '--exclude-standard']);
    if (run.status !== 0) throw new InputError('git ls-files failed: ' + run.stderr.trim());
    files = [...new Set(run.stdout.toString('utf8').split('\0').filter(Boolean))].filter((f) => existsSync(join(root, f)) && statSync(join(root, f)).isFile());
  } else { files = []; walk(root, root, files); }
  const skip = new Set(exclude.map((f) => realpathSync(f)));
  return files.filter((f) => !skip.has(realpathSync(join(root, f)))).sort();
}

const readText = (path) => {
  const bytes = readFileSync(path);
  if (!bytes.includes(0)) { try { return { text: UTF8.decode(bytes), binary: false }; } catch (e) { if (!(e instanceof TypeError)) throw e; } }
  return { text: bytes.toString('latin1'), binary: true };
};
const lineStarts = (text) => { const s = [0]; for (let i = 0; i < text.length; i++) if (text[i] === '\n') s.push(i + 1); return s; };
const position = (starts, index) => { let lo = 0, hi = starts.length - 1; while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (starts[mid] <= index) lo = mid; else hi = mid - 1; } return { line: lo + 1, column: index - starts[lo] + 1 }; };
const hitAt = (file, binary, starts, m) => (binary ? { file, line: 0, column: 0, label: m.label, binary: true } : { file, ...position(starts, m.start), label: m.label, binary: false });

export function scan(root, needles, { decisions = [], useGit = true, exclude = [] } = {}) {
  const hits = [], files = listFiles(root, { useGit, exclude }); let kept = 0;
  for (const file of files) {
    const { text, binary } = readText(join(root, file)), starts = binary ? null : lineStarts(text);
    for (const needle of needles) for (const m of matches(needle, text)) if (decide(decisions, m.label, file)?.keep) kept++; else hits.push(hitAt(file, binary, starts, m));
  }
  hits.sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : a.line - b.line || a.column - b.column || (a.label < b.label ? -1 : 1)));
  return { files: files.length, kept, hits };
}

export function rewrite(text, needles, decisions, file) {
  const all = needles.flatMap((n) => matches(n, text)).sort((a, b) => a.start - b.start || b.end - a.end), chosen = [], open = [];
  for (const m of all) if (!chosen.length || m.start >= chosen.at(-1).end) chosen.push(m);
  let out = '', at = 0, replaced = 0, kept = 0;
  for (const m of chosen) {
    const d = decide(decisions, m.label, file);
    if (d && d.replace !== null) { out += text.slice(at, m.start) + d.replace; at = m.end; replaced++; } else if (d) kept++; else open.push(m);
  }
  return { text: out + text.slice(at), replaced, kept, open };
}

export function apply(root, needles, decisions, { useGit = true, exclude = [] } = {}) {
  const changed = [], unresolved = []; let kept = 0;
  for (const file of listFiles(root, { useGit, exclude })) {
    const path = join(root, file), { text, binary } = readText(path);
    if (binary) { for (const m of needles.flatMap((n) => matches(n, text))) if (decide(decisions, m.label, file)?.keep) kept++; else unresolved.push(hitAt(file, true, null, m)); continue; }
    const result = rewrite(text, needles, decisions, file), starts = lineStarts(text); kept += result.kept;
    for (const m of result.open) unresolved.push(hitAt(file, false, starts, m));
    if (result.text !== text) { const temp = path + '.deid-' + process.pid; writeFileSync(temp, result.text); renameSync(temp, path); changed.push({ file, replaced: result.replaced }); }
  }
  return { changed, kept, unresolved };
}

export function history(root, needles, { decisions = [], revs = ['--all'] } = {}) {
  if (git(root, ['rev-parse', '--git-dir']).status !== 0) throw new InputError('history needs a git repository: ' + root);
  const byLabel = new Map(needles.map((n) => [n.label, { label: n.label, content: [], messages: [] }]));
  const patch = git(root, ['log', ...revs, '-p', '-U0', '--text', '--no-color', '--no-ext-diff', '--no-textconv', '--no-renames', '--diff-merges=first-parent', '--format=%x1eDEID %H']);
  if (patch.status !== 0) throw new InputError('git log failed: ' + patch.stderr.trim());
  let commit = null, path = null, added = [], oldLeft = 0, newLeft = 0;
  const flush = () => {
    if (commit && path && added.length) {
      const body = added.join('\n');
      for (const n of needles) if (matches(n, body).length && !decide(decisions, n.label, path)?.keep) {
        const entries = byLabel.get(n.label).content; if (!entries.some((e) => e.commit === commit && e.path === path)) entries.push({ commit, path });
      }
    }
    added = [];
  };
  for (const line of patch.stdout.toString('utf8').split('\n')) {
    if (oldLeft > 0 || newLeft > 0) { if (line.startsWith('+')) { added.push(line.slice(1)); newLeft--; } else if (line.startsWith('-')) oldLeft--; else if (line.startsWith(' ')) { oldLeft--; newLeft--; } continue; }
    if (line.startsWith('\x1eDEID ')) { flush(); commit = line.slice(6).trim(); path = null; }
    else if (line.startsWith('diff --git ')) { flush(); path = null; }
    else if (line.startsWith('+++ ')) { const t = line.slice(4).replace(/^"(.*)"$/, '$1'); path = t === '/dev/null' ? null : t.replace(/^b\//, ''); }
    else if (line.startsWith('@@ ')) { const hunk = line.match(/^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/); if (hunk) { oldLeft = hunk[1] === undefined ? 1 : Number(hunk[1]); newLeft = hunk[2] === undefined ? 1 : Number(hunk[2]); } }
  }
  flush();
  const log = git(root, ['log', ...revs, '--format=%H%x1f%B%x1e']); if (log.status !== 0) throw new InputError('git log failed: ' + log.stderr.trim());
  let commits = 0;
  for (const entry of log.stdout.toString('utf8').split('\x1e')) {
    const [id, body] = entry.replace(/^\n/, '').split('\x1f'); if (!id || body === undefined) continue; commits++;
    for (const needle of needles) if (matches(needle, body).length) byLabel.get(needle.label).messages.push(id);
  }
  return { revs, commits, needles: [...byLabel.values()].filter((e) => e.content.length || e.messages.length) };
}

const where = (h) => h.file + (h.binary ? ' (not UTF-8 text)' : ':' + h.line + ':' + h.column);
const formatScan = (r) => [...r.hits.map((h) => where(h) + '  ' + h.label), r.hits.length + ' hit(s) in ' + r.files + ' file(s); ' + r.kept + ' kept by decision'].join('\n');
const formatApply = (r) => [...r.changed.map((c) => 'rewrote ' + c.file + ' (' + c.replaced + ' replacement(s))'), ...r.unresolved.map((h) => 'open ' + where(h) + '  ' + h.label + (h.binary ? '  (never rewritten; decide it by hand)' : '  (no decision fits)')), r.changed.length + ' file(s) rewritten; ' + r.kept + ' kept by decision; ' + r.unresolved.length + ' hit(s) still open'].join('\n');
function formatHistory(result) {
  const out = result.needles.flatMap((e) => [e.label, ...e.content.map((c) => '  content ' + c.commit.slice(0, 12) + ' ' + c.path), ...e.messages.map((id) => '  message ' + id.slice(0, 12))]);
  out.push(result.commits + ' commit(s) read from ' + result.revs.join(' ') + '; ' + result.needles.length + ' needle(s) found in history; nothing was rewritten');
  if (result.needles.some((e) => e.content.length)) out.push('Past file contents carry needles. Removing them means rewriting every listed commit and its descendants with a content-rewriting tool, then a force push of each ref; clones, forks and the host may still serve the old commits. That decision is the owner\'s, and this scan ran none of it.');
  if (result.needles.some((e) => e.messages.length)) out.push('Commit messages carry needles: hand the listed commits to the human to run /re0-git.');
  return out.join('\n');
}

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { needles: { type: 'string' }, decisions: { type: 'string' }, rev: { type: 'string', multiple: true, default: [] }, 'no-git': { type: 'boolean' }, json: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  const [command, rootArg] = positionals;
  try {
    if (!['scan', 'apply', 'history'].includes(command) || !rootArg || positionals.length > 2) throw new InputError('name one command and one root');
    const root = resolve(rootArg); if (!existsSync(root) || !statSync(root).isDirectory()) throw new InputError('no such folder: ' + rootArg);
    if (!values.needles) throw new InputError('--needles is required');
    if (command === 'apply' && !values.decisions) throw new InputError('apply needs --decisions');
    const needles = loadNeedles(values.needles), decisions = values.decisions ? loadDecisions(values.decisions, needles) : [], options = { decisions, useGit: !values['no-git'], exclude: [values.needles, values.decisions].filter(Boolean) };
    const result = command === 'scan' ? scan(root, needles, options) : command === 'apply' ? apply(root, needles, decisions, options) : history(root, needles, { decisions, revs: values.rev.length ? values.rev : ['--all'] });
    const open = command === 'scan' ? result.hits.length : command === 'apply' ? result.unresolved.length : result.needles.length;
    console.log(values.json ? JSON.stringify(result) : (command === 'scan' ? formatScan : command === 'apply' ? formatApply : formatHistory)(result));
    return open ? 3 : 0;
  } catch (error) { if (error instanceof InputError) { console.error('deid: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
