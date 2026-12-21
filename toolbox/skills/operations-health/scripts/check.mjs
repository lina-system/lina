#!/usr/bin/env node
// Check the health files of one change: both list the same checks, and every one is healthy after a
// change that was not rolled back. The same files give the same output, so it can be rerun.
// Usage: from the result folder, node check.mjs (it reads ./health-before.json and
// ./health-after.json and takes no arguments).
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 invalid input or usage.
import { readFileSync, realpathSync, statSync } from 'node:fs';
import { join, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const BEFORE = 'health-before.json';
const AFTER = 'health-after.json';
const TIME = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(?:Z|([+-])(\d{2}):(\d{2}))$/;
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);

// The instant in nanoseconds, or undefined for anything that is not a real time with an offset.
// BigInt, because a Date would drop the digits past milliseconds.
function instant(text) {
  const match = typeof text === 'string' && TIME.exec(text);
  if (!match) return undefined;
  const [year, month, day, hour, minute, second] = match.slice(1, 7).map(Number);
  const [fraction = '', sign, offsetHour = '0', offsetMinute = '0'] = match.slice(7);
  if (year < 1 || hour > 23 || minute > 59 || second > 59 || offsetHour > 23 || offsetMinute > 59) return undefined;
  const date = new Date(0);
  // Not Date.UTC, which reads years below 100 as 19xx.
  date.setUTCFullYear(year, month - 1, day);
  // A day or month out of range rolls over into another one.
  if (date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return undefined;
  date.setUTCHours(hour, minute, second);
  const offset = (sign === '-' ? -1 : 1) * (Number(offsetHour) * 60 + Number(offsetMinute));
  return BigInt(date.getTime() - offset * 60_000) * 1_000_000n + BigInt(fraction.padEnd(9, '0'));
}

function checkKeys(object, required, optional, add) {
  for (const key of required) if (!Object.hasOwn(object, key)) add(`needs "${key}"`);
  for (const key of Object.keys(object)) if (!required.includes(key) && !optional.includes(key)) add(`unknown key "${key}"`);
}

// Problems go into `problems`. The result is only usable when none were added.
function parse(file, data, problems) {
  const add = (what) => problems.push(`${file}: ${what}`);
  if (!isObject(data)) return add('is not an object');
  checkKeys(data, file === AFTER ? ['taken_at', 'checks', 'rolled_back'] : ['taken_at', 'checks'], [], add);

  const at = instant(data.taken_at);
  if (Object.hasOwn(data, 'taken_at') && at === undefined) {
    add('taken_at is not a time with an offset, such as 2026-12-15T10:04:30+09:00');
  }
  if (file === AFTER && Object.hasOwn(data, 'rolled_back') && typeof data.rolled_back !== 'boolean') {
    add('rolled_back is not true or false');
  }

  const checks = new Map();
  if (Object.hasOwn(data, 'checks') && !(Array.isArray(data.checks) && data.checks.length)) {
    add('checks is not a list with at least one entry');
  } else {
    for (const [i, entry] of (data.checks ?? []).entries()) {
      const addEntry = (what) => add(`checks[${i}]: ${what}`);
      if (!isObject(entry)) {
        addEntry('is not an object');
        continue;
      }
      checkKeys(entry, ['service', 'check', 'healthy'], ['detail'], addEntry);
      const named = ['service', 'check'].map((key) => {
        const valid = typeof entry[key] === 'string' && NAME.test(entry[key]);
        if (Object.hasOwn(entry, key) && !valid) addEntry(`${key} is not a name`);
        return valid;
      });
      if (Object.hasOwn(entry, 'healthy') && typeof entry.healthy !== 'boolean') addEntry('healthy is not true or false');
      // A lone surrogate is valid JSON here and invalid text to a strict reader of the output.
      if (Object.hasOwn(entry, 'detail') && !(typeof entry.detail === 'string' && entry.detail.isWellFormed())) {
        addEntry('detail is not a string of text');
      }
      if (!named.every(Boolean)) continue;
      // A name cannot hold "/", so the pair is unambiguous.
      const pair = `${entry.service}/${entry.check}`;
      if (checks.has(pair)) addEntry(`${pair} is listed twice`);
      checks.set(pair, entry);
    }
  }
  return { takenAt: data.taken_at, at, rolledBack: data.rolled_back, checks };
}

// The folder holds uploads, so a link must not lead the read out of it.
function load(file, root, problems) {
  const add = (what) => void problems.push(`${file}: ${what}`);
  const outside = 'is not a file inside the result folder';
  let text;
  try {
    const real = realpathSync(join(root, file));
    if (!real.startsWith(join(root, sep)) || !statSync(real).isFile()) return add(outside);
    text = readFileSync(real);
  } catch (err) {
    // The error message holds the absolute path, which differs from run to run.
    return add(err.code === 'ENOENT' ? 'was not uploaded' : outside);
  }
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(text);
  } catch {
    return add('is not UTF-8 text');
  }
  let data;
  try {
    data = JSON.parse(text);
  } catch (err) {
    return add(`is not JSON: ${err.message}`);
  }
  return parse(file, data, problems);
}

function compare(before, after) {
  const problems = [];
  for (const pair of before.checks.keys()) {
    if (!after.checks.has(pair)) problems.push(`${pair} is in ${BEFORE} and not in ${AFTER}`);
  }
  for (const pair of after.checks.keys()) {
    if (!before.checks.has(pair)) problems.push(`${pair} is in ${AFTER} and not in ${BEFORE}`);
  }
  if (after.at < before.at) problems.push(`${AFTER}: taken_at is earlier than the taken_at of ${BEFORE}`);
  return problems;
}

function judge(before, after) {
  const checks = [...before.checks].map(([pair, was]) => {
    const now = after.checks.get(pair);
    return {
      service: was.service,
      check: was.check,
      before: was.healthy,
      after: now.healthy,
      ...(now.detail !== undefined && { detail: now.detail }),
    };
  });
  const reasons = checks
    .filter((entry) => !entry.after)
    .map((entry) => {
      const detail = entry.detail ? `: ${entry.detail}` : '';
      return `${entry.service}/${entry.check}: not healthy after the change${detail}`;
    });
  // Healthy again after a rollback still means the change did not hold. It comes first, so a reader that keeps only
  // the first reasons keeps it.
  if (after.rolledBack) reasons.unshift('the change was rolled back, so it is not proven');
  return {
    result: reasons.length ? 'failed' : 'passed',
    rolled_back: after.rolledBack,
    taken_at: { before: before.takenAt, after: after.takenAt },
    checks,
    reasons,
  };
}

export async function main(argv, { cwd }) {
  const invalid = (problems) => ({ code: 2, out: { result: 'invalid', problems } });
  if (argv.length) return invalid([`usage: node check.mjs, run from the result folder that holds ${BEFORE} and ${AFTER}`]);
  const root = realpathSync(cwd);
  const problems = [];
  const before = load(BEFORE, root, problems);
  const after = load(AFTER, root, problems);
  if (problems.length) return invalid(problems);
  const mismatches = compare(before, after);
  if (mismatches.length) return invalid(mismatches);
  const out = judge(before, after);
  return { code: out.result === 'passed' ? 0 : 1, out };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = await main(process.argv.slice(2), { cwd: process.cwd() });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
