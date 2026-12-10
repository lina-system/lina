#!/usr/bin/env node
// Scan target files for linguist attributes, generated headers, off markers, and style configs above.
// Usage: node scope.mjs <files...> [--json]
// Exit codes: 0 clean; 3 one or more files flagged; 2 usage or unreadable input.
import { existsSync, readFileSync, readdirSync, realpathSync, statSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { dirname, isAbsolute, join, parse, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node scope.mjs <files...> [--json]';
export class InputError extends Error {}

const HEADER_LINES = 10, HEADER = /@generated|\bdo not (?:edit|modify)\b|\bauto-?generated\b|\b(?:code )?generated (?:by|from|file)\b|\bthis file (?:is|was) generated\b/i;
const MARKERS = [/prettier-ignore/, /eslint-disable/, /biome-ignore/, /stylelint-disable/, /@formatter:(?:off|on)/, /\bfmt:\s*(?:off|on|skip)\b/, /\byapf:\s*disable/, /\bisort:\s*skip/, /\bblack:\s*off/, /\bnoqa\b/, /\bpylint:\s*disable/, /rustfmt::skip/, /clang-format\s+(?:off|on)/, /\bnolint\b/, /\brubocop:disable/, /\bdprint-ignore/, /\bautopep8:\s*off/];
const CONFIG_EXACT = new Set(['.editorconfig', '.eslintignore', '.prettierignore', '.stylelintignore', '.git-blame-ignore-revs', 'biome.json', 'biome.jsonc', 'deno.json', 'deno.jsonc', 'pyproject.toml', 'setup.cfg', 'tox.ini', '.flake8', 'ruff.toml', '.ruff.toml', '.pylintrc', 'rustfmt.toml', '.rustfmt.toml', 'clippy.toml', '.clang-format', '.clang-tidy', '.rubocop.yml', '.golangci.yml', '.golangci.yaml', 'dprint.json', '.dprint.json', '.gitattributes']);
const CONFIG_PREFIX = ['.prettierrc', 'prettier.config.', '.eslintrc', 'eslint.config.', '.stylelintrc', 'stylelint.config.', '.golangci.'];
const isConfig = (name) => CONFIG_EXACT.has(name) || CONFIG_PREFIX.some((p) => name.startsWith(p));
const git = (cwd, args) => { const r = spawnSync('git', args, { cwd, encoding: 'utf8' }); return r.status === 0 ? r.stdout : null; };
export const repoRoot = (dir) => { const out = git(dir, ['rev-parse', '--show-toplevel']); return out ? resolve(out.trim()) : null; };

export function attributes(file) {
  const out = git(dirname(file), ['check-attr', '-z', 'linguist-generated', 'linguist-vendored', '--', file]);
  if (!out) return [];
  const parts = out.split('\0'), set = [];
  for (let i = 0; i + 2 < parts.length; i += 3) if (parts[i + 2] === 'set' || parts[i + 2] === 'true') set.push(parts[i + 1]);
  return set;
}

export function scanText(text) {
  const lines = text.split(/\r?\n/), header = lines.slice(0, HEADER_LINES).findIndex((l) => HEADER.test(l)), markers = [];
  lines.forEach((line, i) => { if (MARKERS.some((re) => re.test(line))) markers.push({ line: i + 1, text: line.trim() }); });
  return { header: header < 0 ? null : { line: header + 1, text: lines[header].trim() }, markers };
}

export function configsAbove(file, root) {
  const found = [], top = root ?? parse(dirname(file)).root;
  for (let dir = dirname(file); ; dir = dirname(dir)) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) if (entry.isFile() && isConfig(entry.name)) found.push(join(dir, entry.name));
    if (dir === top || dirname(dir) === dir) break;
  }
  return found;
}

const display = (file) => { const rel = relative(process.cwd(), file); return (rel && !rel.startsWith('..') && !isAbsolute(rel) ? rel : file).split(sep).join('/'); };

export function scope(paths) {
  const files = [];
  for (const raw of paths) {
    const file = resolve(raw);
    if (!existsSync(file)) throw new InputError('no such path: ' + raw);
    if (!statSync(file).isFile()) throw new InputError('not a file: ' + raw);
    const buffer = readFileSync(file), text = buffer.includes(0) ? { header: null, markers: [] } : scanText(buffer.toString('utf8'));
    const root = repoRoot(dirname(file)), attrs = root ? attributes(file) : [];
    files.push({ file: display(file), attributes: attrs, header: text.header, markers: text.markers, configs: configsAbove(file, root).map(display), flagged: attrs.length > 0 || text.header !== null || text.markers.length > 0 });
  }
  return { files };
}

export function format(result) {
  const out = [];
  for (const f of result.files) {
    out.push(f.file + (f.flagged ? '  FLAGGED' : '  clean'), ...f.attributes.map((a) => '  attribute: ' + a));
    if (f.header) out.push('  generated header: line ' + f.header.line + '  ' + f.header.text);
    for (const m of f.markers) out.push('  off marker: line ' + m.line + '  ' + m.text);
    out.push('  configs: ' + (f.configs.length ? f.configs.join(', ') : 'none'));
  }
  out.push(result.files.filter((f) => f.flagged).length + ' flagged in ' + result.files.length + ' file(s)');
  return out.join('\n');
}

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { json: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  if (!positionals.length) { console.error('name at least one file\n' + USAGE); return 2; }
  try { const result = scope(positionals); console.log(values.json ? JSON.stringify(result) : format(result)); return result.files.some((f) => f.flagged) ? 3 : 0; }
  catch (error) { if (error instanceof InputError) { console.error('scope: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
