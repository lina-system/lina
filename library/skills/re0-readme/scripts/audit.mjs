#!/usr/bin/env node
// Audit README.md, AGENTS.md, and package/plugin manifests for audience leaks and drift.
// Usage: node audit.mjs [<repo-root>] [--kind app|cli|library|skills] [--loop-dir <name>]... [--host <owner/repo>] [--strict] [--json] [--rules]
// Exit codes: 0 no fail finding; 1 fail finding, any finding under --strict, or missing AGENTS.md; 2 usage or unreadable input.
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, realpathSync, statSync } from 'node:fs';
import { basename, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

export const KINDS = Object.freeze(['app', 'cli', 'library', 'skills']);
const USAGE = 'usage: node audit.mjs [<repo-root>] [--kind ' + KINDS.join('|') + '] [--loop-dir <name>]... [--host <owner/repo>] [--strict] [--json] [--rules]';
export class InputError extends Error {}
const COMMUNITY = ['readme', 'code_of_conduct', 'contributing', 'license', 'security', 'issue_template', 'pull_request_template'];

function fetchImage(url) { const r = spawnSync('curl', ['-fsSL', url], { maxBuffer: 20 * 1024 * 1024 }); if (r.status !== 0 || !Buffer.isBuffer(r.stdout)) throw new InputError('cannot fetch social preview'); return r.stdout; }

export function readHost(name, run = spawnSync, fetcher = fetchImage) {
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(name)) throw new InputError('expected owner/repo');
  const [owner, repo] = name.split('/'), call = (args) => { const r = run('gh', args, { encoding: 'utf8' }); if (r.status !== 0) throw new InputError('gh api failed: ' + (r.stderr || 'unknown error')); try { return JSON.parse(r.stdout); } catch { throw new InputError('gh api returned invalid JSON'); } };
  const info = call(['api', 'repos/' + name]), readme = call(['api', 'repos/' + name + '/readme']), community = call(['api', 'repos/' + name + '/community/profile']);
  const preview = call(['api', 'graphql', '-f', 'query=query($owner:String!,$name:String!){repository(owner:$owner,name:$name){usesCustomOpenGraphImage openGraphImageUrl}}', '-f', 'owner=' + owner, '-f', 'name=' + repo])?.data?.repository;
  if (!(typeof info.description === 'string' || info.description === null) || !Array.isArray(info.topics) || !info.topics.every(t => typeof t === 'string') || !(typeof info.homepage === 'string' || info.homepage === null) || readme.encoding !== 'base64' || typeof readme.content !== 'string' || !community.files || !COMMUNITY.filter(k => k !== 'security').every(k => Object.hasOwn(community.files, k)) || typeof preview?.usesCustomOpenGraphImage !== 'boolean' || typeof preview.openGraphImageUrl !== 'string') throw new InputError('host response missing required fields');
  let image; if (preview.usesCustomOpenGraphImage) { try { image = fetcher(preview.openGraphImageUrl); } catch (e) { throw new InputError('cannot fetch social preview: ' + e.message); } if (!Buffer.isBuffer(image)) throw new InputError('social preview is not bytes'); }
  return { description: info.description, topics: info.topics, homepage: info.homepage, readme: Buffer.from(readme.content, 'base64').toString('utf8'), community: community.files, customPreview: preview.usesCustomOpenGraphImage, previewUrl: preview.openGraphImageUrl, image };
}

function dimensions(b) {
  if (!Buffer.isBuffer(b)) return null;
  if (b.length >= 24 && b.subarray(0, 8).equals(Buffer.from('89504e470d0a1a0a', 'hex')) && b.toString('ascii', 12, 16) === 'IHDR') return [b.readUInt32BE(16), b.readUInt32BE(20)];
  if (b.length >= 10 && ['GIF87a', 'GIF89a'].includes(b.toString('ascii', 0, 6))) return [b.readUInt16LE(6), b.readUInt16LE(8)];
  if (b.length >= 4 && b[0] === 0xff && b[1] === 0xd8) {
    for (let i = 2; i + 3 < b.length;) {
      if (b[i++] !== 0xff) return null; while (b[i] === 0xff) i++; const marker = b[i++];
      if (marker === 0xd9 || marker === 0xda) break; if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) continue; if (i + 2 > b.length) break;
      const len = b.readUInt16BE(i); if (len < 2 || i + len > b.length) break;
      if ([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf].includes(marker) && len >= 7) return [b.readUInt16BE(i + 5), b.readUInt16BE(i + 3)];
      i += len;
    }
  }
  return null;
}

export function auditHost(surface, { strict = false } = {}) {
  const findings = [], options = [], sentences = (text) => text.match(/[^.!?]*[.!?]+(?=\s|$)/g)?.map(s => s.trim()) || [text];
  const opening = (surface.readme.split(/\r?\n/).map(l => l.trim()).find(l => l && !/^[#[<]/.test(l)) || '').replace(/<br\s*\/?>/gi, ' ').replace(/(\*\*|__|\*|_)(?=\S)([^*_]*?\S)\1/g, '$2');
  if (surface.description !== (sentences(opening).slice(0, sentences(surface.description || '').length).join(' ') || opening)) findings.push({ id: 'H1', text: 'Review description against README opening and claims' });
  if (surface.topics.some(t => !/^[a-z0-9-]+$/.test(t) || t.length > 50)) findings.push({ id: 'H2', text: 'Invalid topic' });
  if (surface.topics.length > 20) findings.push({ id: 'H3', text: 'More than 20 topics' });
  if (!surface.homepage) findings.push({ id: 'H4', text: 'Homepage missing' });
  if (!surface.customPreview) options.push({ id: 'H5', text: 'Optional: a custom social preview replaces the default card, which shows live stars, forks and contributors; upload one only if the image is worth more than those counts' });
  const missing = COMMUNITY.filter(k => !surface.community[k]); if (missing.length) findings.push({ id: 'H6', text: 'Community profile gaps: ' + missing.join(', ') });
  if (Buffer.byteLength(surface.readme) > 500 * 1024) findings.push({ id: 'H7', text: 'README exceeds 500 KiB' });
  if (surface.customPreview) { const s = dimensions(surface.image); if (!s || surface.image.length >= 1000000 || s[0] < 640 || s[1] < 320) findings.push({ id: 'H8', text: 'Social preview must be PNG, JPEG or GIF under 1 MB and at least 640x320; 1280x640 recommended' }); }
  return { findings, options, ok: !strict || findings.length === 0 };
}

const isDir = (p) => existsSync(p) && statSync(p).isDirectory(), subdirs = (dir) => (isDir(dir) ? readdirSync(dir).filter((n) => !n.startsWith('.') && n !== 'node_modules' && isDir(join(dir, n))) : []);
const readJsonFile = (file) => { if (!existsSync(file)) return null; try { return JSON.parse(readFileSync(file, 'utf8')); } catch (e) { if (e instanceof SyntaxError) throw new InputError(file + ' does not parse: ' + e.message); throw e; } };

export function detectKind(dir) {
  const has = (p) => existsSync(join(dir, p)), skillsAt = (base, depth) => subdirs(base).reduce((n, name) => n + (existsSync(join(base, name, 'SKILL.md')) ? 1 : 0) + (depth > 0 ? skillsAt(join(base, name), depth - 1) : 0), 0);
  const skillFolders = skillsAt(dir, 0) + (has('skills') ? skillsAt(join(dir, 'skills'), 1) : 0), pkg = readJsonFile(join(dir, 'package.json'));
  if (skillFolders >= 2 && !(pkg && (pkg.bin || pkg.workspaces))) return 'skills';
  if ((pkg && pkg.bin) || (pkg?.workspaces && has('packages') && subdirs(join(dir, 'packages')).some((n) => readJsonFile(join(dir, 'packages', n, 'package.json'))?.bin)) || (has('Cargo.toml') && has(join('src', 'main.rs'))) || (has('pyproject.toml') && /\[project\.scripts\]/.test(readFileSync(join(dir, 'pyproject.toml'), 'utf8')))) return 'cli';
  if (pkg && (pkg.workspaces || has('apps') || has('index.html') || has('public'))) return 'app';
  return (pkg && (pkg.main || pkg.exports || pkg.module)) || has('Cargo.toml') || has('pyproject.toml') || has('go.mod') ? 'library' : 'app';
}

export const ignoredDotDirs = (dir) => { const f = join(dir, '.gitignore'); return existsSync(f) ? [...new Set(readFileSync(f, 'utf8').split(/\r?\n/).map((l) => l.trim().replace(/^\/|\/$/g, '')).filter((n) => /^\.[\w.-]+$/.test(n)))] : []; };
const escape = (text) => text.replace(/[.*+?^$\{}()|[\]\\]/g, '\\$&'), CHECK_WORDS = /^(\$\s*)?(pnpm|npm|yarn|bun|corepack|npx|cargo|make|go|python3?|uv)\s+(run\s+|-r\s+)?(check|lint|test|typecheck|verify|sweep|walk|gate|audit)/i;
const README_SEV = { app: 'fail', cli: 'note', library: 'note', skills: 'note' }, AGENTS_SEV = { app: 'fail', cli: 'fail', library: 'fail', skills: 'fail' }, NOTE_SEV = { app: 'note', cli: 'note', library: 'note', skills: 'note' }, WARN_SEV = { app: 'warn', cli: 'warn', library: 'warn', skills: 'warn' };

export function buildRules(localDirs) {
  const dirs = localDirs.length ? '(^|[\\s\x60(/])(' + localDirs.map(escape).join('|') + ')/|' : '', r = (id, file, why, re, sev) => ({ id, file, why, re, sev });
  return [
    r('R1', 'README.md', 'a check, lint, test or gate command', /(^|[\s\x60])(pnpm|npm|yarn|bun|corepack|npx|cargo|make|go|python3?|uv|poetry|mvn|gradle)\s+(run\s+|-r\s+)?(check|lint|test|typecheck|verify|sweep|walk|gate|audit)[\w:.-]*/i, README_SEV),
    r('R2', 'README.md', 'a repository script invoked by path', /(^|[\s\x60])(node|python3?|bash|sh|bun|deno)\s+[\w./-]*scripts\/[\w./-]+/, README_SEV),
    r('R3', 'README.md', 'a port number', /\b(localhost|127\.0\.0\.1|0\.0\.0\.0):\d{2,5}\b|\bport\s*:?\s*\d{2,5}\b/i, README_SEV),
    r('R4', 'README.md', 'an environment variable being set or prescribed', /(^|[\s\x60(])[A-Z][A-Z0-9]*_[A-Z0-9_]{2,}=|\b(set|export|give|pass|with)\s+\x60?[A-Z][A-Z0-9]*_[A-Z0-9_]{2,}\x60?(\s|=|$)/, README_SEV),
    r('R5', 'README.md', 'a loop-state or local-only path', new RegExp(dirs + '\\.local\\.(md|json|txt|log|sqlite)\\b|\\*\\.local\\*'), README_SEV),
    r('R6', 'README.md', 'an evidence, capture or transcript path', /(?<![\w-])(evidence|transcripts?|screencasts?|captures?|rollouts?)\/[\w.-]+/i, README_SEV),
    r('R7', 'README.md', 'loop or harness vocabulary', /\b(checkpoint(ed|s)?|sub-?agents?|context window|compaction|force[- ]with[- ]lease|orphan commit|signed commits?|--porcelain|quality gate|gate is green|gates? (are|were) green)\b/i, { ...README_SEV, skills: 'off' }),
    r('R8', 'README.md', 'a process obligation on the reader (before committing, must pass, run before)', /\b(before (committing|merging|opening a PR|a commit)|must (be|pass|stay) green|run (this|these|it) before)\b/i, README_SEV),
    r('R9', 'README.md', 'a code fence whose first command is a check', null, README_SEV),
    r('R10', 'README.md', 'repeated first-column groups: consider one section per group', null, WARN_SEV),
    r('R11', 'README.md', 'status column: consider icons with words and a one-sentence legend', null, NOTE_SEV),
    r('R12', 'README.md', 'mobile support without a phone screenshot', null, { app: 'fail', cli: 'off', library: 'off', skills: 'off' }),
    r('A1', 'AGENTS.md', 'an image', /!\[[^\]]*\]\([^)]*\.(gif|png|jpe?g|webp|svg)\)|<img\s/i, AGENTS_SEV), r('A2', 'AGENTS.md', 'a badge', /img\.shields\.io|\[!\[/i, AGENTS_SEV),
    r('A3', 'AGENTS.md', 'a pitch sentence', /\b(imagine|your team will|the best way to|world[- ]class|blazing(ly)? fast|delightful|effortless(ly)?|seamless(ly)?)\b/i, AGENTS_SEV),
    r('A4', 'AGENTS.md', 'an instruction phrased for a player or end user', /^(press|tap|drag|walk|click)\s+(the\s+)?[A-Z][^\x60{}<>]{0,50}$/im, AGENTS_SEV),
  ];
}

export function parse(text) {
  const lines = [], fences = []; let open = null;
  text.split(/\r?\n/).forEach((raw, i) => {
    const n = i + 1;
    if (/^\s*(\x60{3,}|~{3,})/.test(raw)) { open ? (fences.push(open), open = null) : (open = { start: n, first: '' }); lines.push({ n, raw, code: true }); }
    else if (open) { if (!open.first && raw.trim()) open.first = raw.trim(); lines.push({ n, raw, code: true }); } else lines.push({ n, raw, code: false });
  });
  if (open) fences.push(open); return { lines, fences };
}

function scan(root, file, kind, rules) {
  const path = join(root, file); if (!existsSync(path)) return { file, missing: true, hits: [] };
  const { lines, fences } = parse(readFileSync(path, 'utf8')), hits = [], byId = (id) => rules.find((r) => r.id === id);
  const pushRule = (rule, line, text) => hits.push({ line, id: rule.id, sev: rule.sev[kind], why: rule.why, text: text.slice(0, 120) });
  const live = rules.filter((r) => r.file === file && r.re && r.sev[kind] !== 'off');
  for (const line of lines) if (line.raw.trim() && !(line.code && (file === 'AGENTS.md' || kind !== 'app'))) for (const r of live) if (r.re.test(line.raw)) pushRule(r, line.n, line.raw.trim());
  const r9 = byId('R9'); if (file === 'README.md' && r9.sev[kind] !== 'off') for (const fence of fences) if (CHECK_WORDS.test(fence.first)) pushRule(r9, fence.start, fence.first);
  if (file === 'README.md' && kind === 'app') {
    const walk = (dir) => readdirSync(dir, { withFileTypes: true }).some((e) => {
      if (e.name.startsWith('.') || ['node_modules', 'dist', 'build'].includes(e.name)) return false;
      const p = join(dir, e.name); if (e.isDirectory()) return walk(p); if (!e.isFile()) return false;
      if (/^(manifest.*\.webmanifest|manifest\.json|capacitor\.config\.[cm]?[jt]s|app\.json)$/i.test(e.name)) return true;
      if (!/\.(html?|[cm]?[jt]sx?)$/i.test(e.name)) return false;
      const c = readFileSync(p, 'utf8'); return /<meta\b[^>]*\bname\s*=\s*["']viewport["']/i.test(c) || /(?:viewport|width)[^\n]{0,80}\b320\b/i.test(c);
    });
    if (walk(root) && !lines.some(({ raw, code }) => !code && /(?:!\[[^\]]*(?:phone|mobile)[^\]]*\]\([^)]*\)|!\[[^\]]*\]\([^)]*(?:phone|mobile)[^)]*\)|<img\b[^>]*(?:phone|mobile)[^>]*>)/i.test(raw))) pushRule(byId('R12'), 1, 'README has no phone image');
  }
  if (file === 'README.md') {
    const tableRow = (raw) => raw.trim().startsWith('|') ? raw.trim().slice(1).replace(/\|$/, '').split(/(?<!\\)\|/).map((c) => c.trim()) : null;
    for (let i = 0; i + 2 < lines.length; i++) {
      const header = !lines[i].code && tableRow(lines[i].raw), sep = !lines[i + 1].code && tableRow(lines[i + 1].raw);
      if (!header || !sep || sep.length !== header.length || !sep.every((c) => /^:?-{3,}:?$/.test(c))) continue;
      const rows = []; let j = i + 2;
      for (; j < lines.length && !lines[j].code; j++) { const cells = tableRow(lines[j].raw); if (!cells || cells.length !== header.length) break; rows.push(cells); }
      if (rows.some((row, idx) => idx && row[0] && row[0] === rows[idx - 1][0])) pushRule(byId('R10'), lines[i].n, lines[i].raw.trim());
      if (header.some((_, col) => { const vals = rows.map((row) => row[col]), uniq = new Set(vals); return vals.length >= 2 && uniq.size >= 2 && uniq.size <= 5 && vals.every((v) => /^[A-Za-z]+$/.test(v)) && uniq.size < vals.length; })) pushRule(byId('R11'), lines[i].n, lines[i].raw.trim());
      i = j - 1;
    }
  }
  return { file, missing: false, lines: lines.length, hits: hits.sort((a, b) => a.line - b.line || a.id.localeCompare(b.id)) };
}

export const MANIFESTS = Object.freeze(['package.json', '.claude-plugin/plugin.json', '.claude-plugin/marketplace.json', '.codex-plugin/plugin.json', '.agents/plugins/marketplace.json']);
export const MANIFEST_RULES = Object.freeze([{ id: 'M1', why: 'a manifest name differs from the repository name' }, { id: 'M2', why: 'a manifest address names another repository of the same owner' }, { id: 'M3', why: 'a plugin skills list and the skill folders disagree' }, { id: 'M4', why: 'a skill folder whose agents/openai.yaml is missing or never names $<skill>' }]);
export const normalizeName = (name) => String(name).replace(/^@[^/]+\//, '').toLowerCase().replace(/[^a-z0-9]/g, '');
export function repositoryName(root) { const r = spawnSync('git', ['-C', root, 'remote', 'get-url', 'origin'], { encoding: 'utf8' }), m = r.status === 0 && r.stdout.trim().match(/github\.com[:/]([^/]+)\/([^/]+?)(\.git)?$/); return m ? { owner: m[1], name: m[2] } : { owner: null, name: basename(root) }; }
export function skillFolders(root) {
  const found = [], walk = (base, rel, depth) => { for (const name of subdirs(base)) { const p = rel + '/' + name; if (existsSync(join(base, name, 'SKILL.md'))) found.push(p); else if (depth > 0) walk(join(base, name), p, depth - 1); } };
  for (const name of subdirs(root)) if (existsSync(join(root, name, 'SKILL.md'))) found.push(name);
  if (isDir(join(root, 'skills'))) walk(join(root, 'skills'), 'skills', 1); return found.sort();
}
const strings = (value) => (typeof value === 'string' ? [value] : value && typeof value === 'object' ? Object.values(value).flatMap(strings) : []);

export function auditManifests(root) {
  const repo = repositoryName(root), hits = [], folders = skillFolders(root), hit = (id, file, text) => hits.push({ file, line: 1, id, sev: 'fail', why: MANIFEST_RULES.find((r) => r.id === id).why, text });
  for (const file of MANIFESTS) {
    const data = readJsonFile(join(root, file)); if (!data) continue;
    for (const name of [data.name, ...(Array.isArray(data.plugins) ? data.plugins.map((p) => p?.name) : [])].filter((n) => typeof n === 'string')) if (normalizeName(name) !== normalizeName(repo.name)) hit('M1', file, name + ' (repository ' + repo.name + ')');
    if (repo.owner) for (const text of strings(data)) for (const m of text.matchAll(/github\.com\/([\w.-]+)\/([\w.-]+?)(?:\.git)?(?=[/#?]|$)/gi)) if (m[1].toLowerCase() === repo.owner.toLowerCase() && m[2].toLowerCase() !== repo.name.toLowerCase()) hit('M2', file, m[0]);
    if (Array.isArray(data.skills)) { const listed = data.skills.map((s) => String(s).replace(/^\.\//, '').replace(/\/$/, '')); for (const f of folders) if (!listed.includes(f)) hit('M3', file, f + ' is not listed'); for (const l of listed) if (!folders.includes(l)) hit('M3', file, l + ' is listed but is not a skill folder'); }
  }
  for (const folder of folders) { const file = folder + '/agents/openai.yaml', name = folder.split('/').at(-1); if (!existsSync(join(root, file))) hit('M4', file, 'missing'); else if (!readFileSync(join(root, file), 'utf8').includes('$' + name)) hit('M4', file, 'never names $' + name); }
  return { file: 'manifests', missing: false, repository: repo.name, hits: hits.sort((a, b) => a.file.localeCompare(b.file) || a.id.localeCompare(b.id)) };
}

export function audit(root, { kind, loopDirs = [], strict = false } = {}) {
  if (!isDir(root)) throw new InputError('not a directory: ' + root);
  if (kind !== undefined && !KINDS.includes(kind)) throw new InputError('kind must be one of ' + KINDS.join(', '));
  const resolvedKind = kind ?? detectKind(root), localDirs = [...new Set([...ignoredDotDirs(root), ...loopDirs])], rules = buildRules(localDirs);
  const readme = scan(root, 'README.md', resolvedKind, rules), agents = scan(root, 'AGENTS.md', resolvedKind, rules), manifests = auditManifests(root), all = [...readme.hits, ...agents.hits, ...manifests.hits];
  for (const hit of all) hit.failing = hit.sev === 'fail' || (strict && (hit.sev === 'note' || hit.sev === 'warn'));
  const fails = all.filter((h) => h.failing).length + (agents.missing ? 1 : 0);
  return { root, kind: resolvedKind, kindSource: kind ? 'given' : 'detected', strict, localDirs, readme, agents, manifests, fails, notes: all.length - all.filter((h) => h.failing).length, ok: fails === 0 };
}

export function format(result) {
  const out = ['kind ' + result.kind + ' (' + result.kindSource + ')' + (result.strict ? ', strict' : '')];
  for (const r of [result.readme, result.agents]) {
    if (r.missing) { out.push(r.file + ': missing' + (r.file === 'AGENTS.md' ? ' (agent material in README usually means this file does not exist yet)' : '')); continue; }
    const failed = r.hits.filter((h) => h.failing).length;
    out.push(r.file + ': ' + (r.hits.length ? failed + ' fail, ' + (r.hits.length - failed) + ' note' : 'clean') + ' (' + r.lines + ' lines)');
    for (const h of r.hits) out.push('  ' + (h.failing ? 'FAIL ' : h.sev + ' ') + h.id + ' L' + h.line + ' ' + h.why + ': ' + h.text);
  }
  const m = result.manifests; out.push('manifests: ' + (m.hits.length ? m.hits.length + ' fail' : 'clean') + ' (repository ' + m.repository + ')');
  for (const h of m.hits) out.push('  FAIL ' + h.id + ' ' + h.file + ' ' + h.why + ': ' + h.text);
  out.push(result.fails ? 'AUDIENCE RED ' + result.fails : 'AUDIENCE GREEN' + (result.notes ? ' (' + result.notes + ' note)' : ''));
  return out.join('\n');
}

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { host: { type: 'string' }, kind: { type: 'string' }, 'loop-dir': { type: 'string', multiple: true, default: [] }, strict: { type: 'boolean' }, json: { type: 'boolean' }, rules: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (error instanceof TypeError) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  if (values.host !== undefined) {
    if (positionals.length || values.kind !== undefined || values['loop-dir'].length || values.rules) { console.error('host cannot be combined with a root, --kind, --loop-dir or --rules'); return 2; }
    try { const r = auditHost(readHost(values.host), { strict: values.strict }); console.log(values.json ? JSON.stringify(r) : [...r.findings.map(f => f.id + ' ' + f.text), ...r.options.map(o => 'option ' + o.id + ' ' + o.text)].join('\n') || 'HOST GREEN'); return r.ok ? 0 : 1; }
    catch (error) { if (!(error instanceof InputError)) throw error; console.error('audit: ' + error.message); return 2; }
  }
  if (values.rules) { for (const r of buildRules([])) console.log(r.id + '  ' + r.file.padEnd(9) + ' ' + KINDS.map((k) => k + '=' + r.sev[k]).join(' ') + '  ' + r.why); for (const r of MANIFEST_RULES) console.log(r.id + '  manifests ' + KINDS.map((k) => k + '=fail').join(' ') + '  ' + r.why); return 0; }
  if (positionals.length > 1) { console.error('one repository root at most\n' + USAGE); return 2; }
  try { const r = audit(positionals[0] ?? process.cwd(), { kind: values.kind, loopDirs: values['loop-dir'], strict: values.strict === true }); console.log(values.json ? JSON.stringify(r) : format(r)); return r.fails ? 1 : 0; }
  catch (error) { if (error instanceof InputError) { console.error('audit: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
