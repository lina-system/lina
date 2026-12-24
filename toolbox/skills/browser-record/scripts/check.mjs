#!/usr/bin/env node
// Check the record of one browser or desktop run: each choice rests on a complete list, and each change
// was sent once and has a receipt read afterwards. The same file gives the same output, so it can be rerun.
// Usage: from the result folder, node check.mjs (it reads ./record.json and takes no arguments).
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 invalid input or usage.
import { readFileSync, realpathSync, statSync } from 'node:fs';
import { join, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const RECORD = 'record.json';
const TIME = /^\d{4}-(\d{2})-(\d{2})T([01]\d|2[0-3]):[0-5]\d:[0-5]\d(\.\d{1,9})?(Z|[+-]([01]\d|2[0-3]):[0-5]\d)$/;
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const isText = (value) => typeof value === 'string' && value.trim() !== '' && value.isWellFormed();
const isCount = (value) => Number.isSafeInteger(value) && value >= 0;
const isName = (value) => typeof value === 'string' && NAME.test(value);

function isTime(value) {
  const match = typeof value === 'string' && TIME.exec(value);
  if (!match) return false;
  // Date.parse rolls 30 February over into March.
  const day = new Date(`${value.slice(0, 10)}T00:00:00Z`);
  return day.getUTCMonth() + 1 === Number(match[1]) && day.getUTCDate() === Number(match[2]);
}

function isPage(value) {
  if (!isText(value)) return false;
  if (value.startsWith('app:')) return isText(value.slice(4));
  const url = URL.parse(value);
  return url !== null && ['http:', 'https:'].includes(url.protocol) && url.username === '' && url.password === '';
}

const orNull = (test) => (value) => value === null || test(value);
const READ = {
  id: [isName, 'is not a name'],
  at: [isTime, 'is not a time with an offset, such as 2026-12-15T10:04:30+09:00'],
  page: [isPage, 'is not an http or https address with no sign-in, or app:<name>'],
  saw: [isText, 'is not text'],
};
const CHOICE = {
  want: [isText, 'is not text'],
  total: [orNull(isCount), 'is not a whole number or null'],
  items: [Array.isArray, 'is not a list'],
  chosen: [orNull(isText), 'is not text or null'],
  fallback: [orNull(isText), 'is not text or null'],
};
const ITEM = {
  name: [isText, 'is not text'],
  fits: [(value) => typeof value === 'boolean', 'is not true or false'],
  read: [isName, 'is not a name'],
};
const CHANGE = {
  what: [isText, 'is not text'],
  to: READ.page,
  at: READ.at,
  sent: [(value) => isCount(value) && value > 0, 'is not a whole number above 0'],
  receipt: [orNull(isName), 'is not a name or null'],
};
const LIST = [Array.isArray, 'is not a list'];

// Adds every problem of `object` under `shape`, and says whether there was none.
function holds(object, shape, where, problems) {
  const before = problems.length;
  if (!isObject(object)) {
    problems.push(`${where} is not an object`);
    return false;
  }
  for (const [key, [test, why]] of Object.entries(shape)) {
    if (!Object.hasOwn(object, key)) problems.push(`${where} needs "${key}"`);
    else if (!test(object[key])) problems.push(`${where}: ${key} ${why}`);
  }
  for (const key of Object.keys(object)) if (!Object.hasOwn(shape, key)) problems.push(`${where}: unknown key "${key}"`);
  return problems.length === before;
}

function check(record) {
  const problems = [];
  if (!holds(record, { reads: LIST, choices: LIST, changes: LIST }, RECORD, problems)) return { problems };
  const reads = new Map();
  if (!record.reads.length) problems.push('reads has no entry');
  for (const [i, read] of record.reads.entries()) {
    if (!holds(read, READ, `reads[${i}]`, problems)) continue;
    if (reads.has(read.id)) problems.push(`reads[${i}]: ${read.id} is used twice`);
    reads.set(read.id, read);
  }
  const known = (id, where) => {
    if (!reads.has(id)) problems.push(`${where} names the read ${id}, which is not in reads`);
  };
  for (const [i, choice] of record.choices.entries()) {
    const where = `choices[${i}]`;
    if (!holds(choice, CHOICE, where, problems)) continue;
    const names = new Set();
    for (const [n, item] of choice.items.entries()) {
      if (!holds(item, ITEM, `${where}.items[${n}]`, problems)) continue;
      if (names.has(item.name)) problems.push(`${where}.items[${n}]: ${item.name} is listed twice`);
      names.add(item.name);
      known(item.read, `${where}.items[${n}]`);
    }
    if (choice.chosen !== null && !names.has(choice.chosen)) problems.push(`${where}: chosen is not one of its items`);
    if (choice.chosen !== null && choice.fallback !== null) problems.push(`${where} has both a chosen item and a fallback`);
    if (choice.total !== null && choice.total < choice.items.length) problems.push(`${where} lists more items than its total`);
  }
  for (const [i, change] of record.changes.entries()) {
    if (holds(change, CHANGE, `changes[${i}]`, problems) && change.receipt !== null) known(change.receipt, `changes[${i}]`);
  }
  return problems.length ? { problems } : { reads };
}

function choose({ want, total, items, chosen, fallback }) {
  const seen = `${items.length} of ${total ?? 'an unknown number of'} items seen`;
  if (total !== items.length) {
    const taken = chosen ?? fallback;
    return { outcome: 'unresolved', why: taken === null ? `unresolved, ${seen}` : `${taken} was taken from a list that is not complete, ${seen}` };
  }
  if (chosen !== null) {
    const fits = items.find((item) => item.name === chosen).fits;
    return { outcome: 'chosen', why: fits ? null : `${chosen} was chosen, and its own details do not fit` };
  }
  const fitting = items.find((item) => item.fits);
  const outcome = fallback === null ? 'none' : 'fallback';
  if (!fitting) return { outcome, why: null };
  return { outcome, why: `${fitting.name} fits, and ${fallback === null ? 'nothing was chosen' : `the fallback ${fallback} was taken`}` };
}

function settle({ at, sent, receipt }, reads) {
  if (sent > 1) return `sent ${sent} times`;
  if (receipt === null) return 'no receipt was found, so its outcome is unknown';
  return Date.parse(reads.get(receipt).at) < Date.parse(at) ? `the receipt ${receipt} was read before it was sent` : null;
}

function judge(record, reads) {
  const choices = record.choices.map((choice) => ({ want: choice.want, ...choose(choice) }));
  const changes = record.changes.map((change) => ({ what: change.what, why: settle(change, reads) }));
  const reasons = [
    ...changes.filter(({ why }) => why).map(({ what, why }) => `${what}: ${why}`),
    ...choices.filter(({ why }) => why).map(({ want, why }) => `${want}: ${why}`),
  ];
  return {
    result: reasons.length ? 'failed' : 'passed',
    reads: reads.size,
    choices: choices.map(({ want, outcome }) => ({ want, outcome })),
    changes: changes.map(({ what, why }) => ({ what, settled: why === null })),
    reasons,
  };
}

// The folder holds uploads, so a link must not lead the read out of it.
function load(root) {
  const outside = { problem: `${RECORD} is not a file inside the result folder` };
  let bytes;
  try {
    const real = realpathSync(join(root, RECORD));
    if (!real.startsWith(join(root, sep)) || !statSync(real).isFile()) return outside;
    bytes = readFileSync(real);
  } catch (err) {
    // The error message holds the absolute path, which differs from run to run.
    return err.code === 'ENOENT' ? { problem: `${RECORD} was not uploaded` } : outside;
  }
  try {
    return { record: JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes)) };
  } catch (err) {
    return { problem: `${RECORD} is not UTF-8 JSON: ${err.message}` };
  }
}

export async function main(argv, { cwd }) {
  const invalid = (problems) => ({ code: 2, out: { result: 'invalid', problems } });
  if (argv.length) return invalid([`usage: node check.mjs, run from the result folder that holds ${RECORD}`]);
  const { record, problem } = load(realpathSync(cwd));
  if (problem) return invalid([problem]);
  const { reads, problems } = check(record);
  if (problems) return invalid(problems);
  const out = judge(record, reads);
  return { code: out.result === 'passed' ? 0 : 1, out };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = await main(process.argv.slice(2), { cwd: process.cwd() });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
