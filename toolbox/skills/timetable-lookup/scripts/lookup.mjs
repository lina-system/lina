#!/usr/bin/env node
// Look up planned trains in the one workbook that ../references/source.json pins. It makes at most one request, a GET
// of that file with no query, and matches the stations, date and times here.
// Usage: from the result folder,
//   node lookup.mjs --from 서울 --to 부산 --date 2026-12-28 --after 08:00 --before 09:00
// Both ends of the window count. Writes timetable.json, and timetable.xlsx when a workbook was read.
// Prints the same JSON. Exit codes: 0 an answer; 1 no answer, with the reason; 2 an invalid request.
import { readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { ANSWERS, fromWorkbook, withoutWorkbook } from './timetable.mjs';

const MAX_FILE = 16 * 1024 * 1024;
const LIMIT_MS = 30_000;

export const reviewedSource = () =>
  JSON.parse(readFileSync(new URL('../references/source.json', import.meta.url), 'utf8'));

// One attempt. A redirect is not followed, since it could name a host nobody reviewed.
async function download(url, fetch, limitMs) {
  const signal = AbortSignal.timeout(limitMs);
  try {
    const response = await fetch(url, { redirect: 'manual', signal });
    if (response.status !== 200) {
      await response.body?.cancel();
      return { result: 'unreachable', detail: `HTTP ${response.status}` };
    }
    const chunks = [];
    let size = 0;
    for await (const chunk of response.body) {
      size += chunk.length;
      if (size > MAX_FILE) return { result: 'unreachable', detail: `the file is larger than ${MAX_FILE} bytes` };
      chunks.push(chunk);
    }
    return { bytes: Buffer.concat(chunks) };
  } catch (error) {
    if (signal.aborted) return { result: 'timeout', detail: `no complete file within ${limitMs} ms` };
    return { result: 'unreachable', detail: error.cause?.code ?? error.message };
  }
}

export async function main(argv, { cwd, source = reviewedSource(), fetch = globalThis.fetch, limitMs = LIMIT_MS }) {
  const text = { type: 'string' };
  const options = { from: text, to: text, date: text, after: text, before: text };
  let request;
  try {
    request = { ...parseArgs({ args: argv, options }).values };
  } catch (error) {
    return { code: 2, out: { result: 'invalid_request', problems: [error.message] } };
  }
  let out = withoutWorkbook(source, request);
  if (!out) {
    const { bytes, ...failed } = await download(source.workbook.url, fetch, limitMs);
    if (bytes) {
      writeFileSync(join(cwd, 'timetable.xlsx'), bytes);
      out = fromWorkbook(source, request, bytes);
    } else {
      out = { ...failed, request };
    }
  }
  out = { ...out, looked_up_at: new Date().toISOString() };
  writeFileSync(join(cwd, 'timetable.json'), `${JSON.stringify(out, null, 2)}\n`);
  const code = ANSWERS.includes(out.result) ? 0 : out.result === 'invalid_request' ? 2 : 1;
  return { code, out };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = await main(process.argv.slice(2), { cwd: process.cwd() });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
