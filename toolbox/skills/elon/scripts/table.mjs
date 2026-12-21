#!/usr/bin/env node
// Check that an elon item table is filled for each row's verdict before the approval stop is shown.
// Usage: node table.mjs <file> [--json]
// Exit codes: 0 filled; 1 problem found; 2 usage, unreadable file, or missing table.
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node table.mjs <file> [--json]';
export const COLUMNS = ['Item', 'Serves', 'Source', 'Holds', 'Bought', 'Orphans', 'Re-add', 'Verdict', 'Reason'];
export const VERDICTS = ['keep', 'mandated', 'remove', 'defer', 'simplify', 'accelerate', 'automate', 'ask', 'stopped'];
const COMBINABLE = ['simplify', 'accelerate', 'automate'], HOLDS = ['yes', 'no', 'unknown'], DATE = /\b\d{4}-\d{2}-\d{2}\b/;
export class InputError extends Error {}
export const cells = (line) => line.trim().replace(/^\|/, '').replace(/(?<!\\)\|$/, '').split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, '|'));

export function findTable(text) {
  const lines = text.split(/\r?\n/);
  for (let i = 0; i + 1 < lines.length; i++) {
    if (!lines[i].trim().startsWith('|')) continue;
    const head = cells(lines[i]);
    if (!COLUMNS.every((c) => head.includes(c)) || !/^\|?\s*:?-{3,}/.test(lines[i + 1].trim())) continue;
    const rows = [];
    for (let j = i + 2; j < lines.length && lines[j].trim().startsWith('|'); j++) {
      const values = cells(lines[j]); rows.push({ line: j + 1, row: Object.fromEntries(head.map((name, k) => [name, values[k] ?? ''])) });
    }
    return rows;
  }
  return null;
}

export function checkRow(row) {
  const problems = [], verdicts = row.Verdict.toLowerCase().split('+').map((v) => v.trim()).filter(Boolean);
  const verdict = verdicts.length === 1 ? verdicts[0] : 'several', holds = row.Holds.toLowerCase().split(/[\s,;]/)[0];
  const need = (name, why) => { if (!row[name]) problems.push(name + ' is empty' + (why ? ': ' + why : '')); };
  if (verdict === 'stopped') { need('Item'); need('Reason', 'say what stopped the run before this row'); return problems; }
  if (verdict === 'several') { const alone = verdicts.filter((v) => !COMBINABLE.includes(v)); if (alone.length) problems.push('verdict "' + row.Verdict + '" joins ' + alone.join(', ') + ', which stands alone; only ' + COMBINABLE.join(', ') + ' combine with +'); }
  else if (!VERDICTS.includes(verdict)) problems.push('verdict "' + row.Verdict + '" is not one of ' + VERDICTS.join(', '));
  if (!HOLDS.includes(holds)) problems.push('Holds must be yes, no or unknown');
  if (verdict === 'remove' && holds === 'unknown') problems.push('a removal with an unknown source is an owner question: make the verdict ask');
  need('Item'); need('Serves', 'name the goal or parent need the item serves'); need('Source', 'name the person who gave it, or say no one was found');
  if (verdict !== 'ask') need('Bought', 'say what the item buys, or that it buys nothing now');
  if (verdict === 'remove' || verdict === 'defer') { need('Orphans', 'list what depends on the item, or write none'); need('Re-add', 'say what putting it back would cost'); }
  need('Reason', verdict === 'ask' ? 'write the question for the owner' : '');
  if (verdict === 'defer' && row.Reason && !DATE.test(row.Reason)) problems.push('a deferral names its resume or stop condition with a date (YYYY-MM-DD) in Reason');
  return problems;
}

export function check(path) {
  if (!existsSync(path)) throw new InputError('no such file: ' + path);
  const rows = findTable(readFileSync(path, 'utf8'));
  if (!rows) throw new InputError('no item table with the columns ' + COLUMNS.join(', ') + ' in ' + path);
  const problems = rows.flatMap(({ line, row }) => checkRow(row).map((message) => ({ line, item: row.Item, message })));
  return { file: path, rows: rows.length, problems, ok: problems.length === 0 };
}

export const format = (result) => [...result.problems.map((p) => result.file + ':' + p.line + ' ' + (p.item || '(no item)') + ': ' + p.message), result.ok ? result.rows + ' row(s) filled for their verdicts' : 'FAIL: ' + result.problems.length + ' problem(s)'].join('\n');

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { json: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  if (positionals.length !== 1) { console.error('name exactly one file\n' + USAGE); return 2; }
  try { const result = check(positionals[0]); console.log(values.json ? JSON.stringify(result) : format(result)); return result.ok ? 0 : 1; }
  catch (error) { if (error instanceof InputError) { console.error('table: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
