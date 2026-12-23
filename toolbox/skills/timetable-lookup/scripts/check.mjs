#!/usr/bin/env node
// Check one timetable lookup: search the kept workbook again for the recorded request and compare. It opens no
// connection, and the same files give the same output, so the core can rerun it.
// Usage: from the result folder, node check.mjs (it reads ./timetable.json and, when the workbook decides,
// ./timetable.xlsx, and takes no arguments).
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 invalid input or usage.
import { readFileSync, realpathSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { reviewedSource } from './lookup.mjs';
import { ANSWERS, fromWorkbook, withoutWorkbook } from './timetable.mjs';

export function main(argv, { cwd, source = reviewedSource() }) {
  const invalid = (problem) => ({ code: 2, out: { result: 'invalid', problems: [problem] } });
  const failed = (reason) => ({ code: 1, out: { result: 'failed', reasons: [reason] } });
  if (argv.length) return invalid('usage: node check.mjs, run from the result folder that holds timetable.json');
  let recorded;
  try {
    recorded = JSON.parse(readFileSync(join(cwd, 'timetable.json'), 'utf8'));
  } catch {
    return invalid('timetable.json is missing or is not JSON');
  }
  const { looked_up_at: at, ...claimed } = recorded ?? {};
  // Both exactly as the lookup writes them.
  const timed = typeof at === 'string' && !Number.isNaN(Date.parse(at)) && new Date(at).toISOString() === at;
  const asked = Object.entries(claimed.request ?? {});
  const five = asked.map(([key]) => key).sort().join() === 'after,before,date,from,to';
  if (!timed || !five || asked.some(([, value]) => typeof value !== 'string')) {
    return invalid('timetable.json needs a request and the time it was looked up');
  }
  let found = withoutWorkbook(source, claimed.request);
  if (!found) {
    let bytes;
    try {
      bytes = readFileSync(join(cwd, 'timetable.xlsx'));
    } catch {
      return invalid('timetable.xlsx is missing, so the trains cannot be checked');
    }
    found = fromWorkbook(source, claimed.request, bytes);
  }
  if (!ANSWERS.includes(found.result)) {
    return failed(`no answer: ${[found.result, found.code ?? found.reason].filter(Boolean).join(', ')}`);
  }
  // Through JSON, as the recorded result was.
  if (!isDeepStrictEqual(claimed, JSON.parse(JSON.stringify(found)))) {
    return failed(`timetable.json does not hold what the workbook gives, which is ${found.result}`);
  }
  return { code: 0, out: { result: 'passed', answer: found.result, trains: found.trains?.length ?? 0 } };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = main(process.argv.slice(2), { cwd: process.cwd() });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
