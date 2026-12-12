import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { execFile } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const script = join(dirname(fileURLToPath(import.meta.url)), 'check.mjs');
const dir = mkdtempSync(join(tmpdir(), 'sourcechk-'));

// A made-up town report, with the figures split by tags and entities the way pages carry them.
const PAGES = {
  '/report.html': ['text/html; charset=utf-8',
    '<html><head><style>p{}</style><script>var total = "9,999 mm";</script></head><body>' +
    '<h1>Harbor Town Water Report</h1><p>Rainfall in 2024 was <b>1,240</b>&nbsp;mm, up from 1,100 mm in 2023.</p>' +
    '<p>Reservoir use fell to 61&#37; of capacity.</p></body></html>'],
  '/notes.txt': ['text/plain', 'Field notes.\nThe survey counted   412 wells\nacross the district.\n'],
  '/scan.pdf': ['application/pdf', '%PDF-1.7 412 wells'],
};
let base;
const server = createServer((req, res) => {
  if (req.url === '/moved') return res.writeHead(302, { location: '/report.html' }).end();
  const page = PAGES[req.url];
  if (!page) return res.writeHead(404).end('not here');
  res.writeHead(200, { 'content-type': page[0] }).end(page[1]);
});

before(async () => {
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  base = `http://127.0.0.1:${server.address().port}`;
});
after(() => {
  server.close();
  rmSync(dir, { recursive: true, force: true });
});

const source = (id, path, extra = {}) => ({
  id, title: `Harbor Town ${id}`, url: `${base}${path}`,
  published_on: '2025-03-14', period_start: '2024-01-01', period_end: '2024-12-31',
  read_at: '2026-12-10T09:30:00+09:00', ...extra,
});
const RAIN = { source: 'report', quote: 'Rainfall in 2024 was 1,240 mm', value: '1,240 mm' };

let files = 0;
function run(body) {
  const file = join(dir, `sources-${files++}.json`);
  writeFileSync(file, JSON.stringify(body));
  return new Promise((done) => {
    execFile(process.execPath, [script, file, '--timeout-ms', '5000'], (err, stdout) => {
      done({ status: err ? err.code : 0, stdout, out: JSON.parse(stdout) });
    });
  });
}
const verdicts = (out) => Object.fromEntries(out.claims.map((c) => [c.id, c.verdict]));

test('a report whose quotes and computed values hold passes', async () => {
  const { status, out } = await run({
    sources: [source('report', '/report.html'), source('notes', '/notes.txt', { published_on: null, period_start: null, period_end: null })],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'wells', evidence: [{ source: 'notes', quote: 'counted 412 wells across', value: '412 wells' }] },
      { id: 'rise', value: '12.7%', calc: { expr: '(now - before) / before * 100', digits: 1 }, evidence: [
        { ...RAIN, value: '1,240', name: 'now' },
        { source: 'report', quote: 'up from 1,100 mm in 2023', value: '1,100', name: 'before' },
      ] },
    ],
  });
  assert.equal(status, 0);
  assert.equal(out.result, 'passed');
  assert.deepEqual(verdicts(out), { rain: 'verified', wells: 'verified', rise: 'verified' });
  const [span] = out.claims[0].evidence.map((e) => e.span);
  assert.equal(span[1] - span[0], '1,240 mm'.length);
  assert.ok(Math.abs(out.claims[2].calc.computed - 12.727) < 0.001);
});

test('a quoted value the source does not hold fails its claim', async () => {
  const { status, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'wrong', evidence: [{ source: 'report', quote: 'Rainfall in 2024 was 1,420 mm', value: '1,420 mm' }] },
      { id: 'script', evidence: [{ source: 'report', quote: 'total = "9,999 mm"', value: '9,999 mm' }] },
    ],
  });
  assert.equal(status, 1);
  assert.equal(out.result, 'failed');
  assert.deepEqual(verdicts(out), { rain: 'verified', wrong: 'failed', script: 'failed' });
  assert.equal(out.claims[1].evidence[0].found, false);
});

test('a source that does not open fails the claims resting on it', async () => {
  const { status, out } = await run({
    sources: [
      source('report', '/moved'),
      source('gone', '/gone'),
      source('scan', '/scan.pdf'),
      source('down', '/', { url: 'http://127.0.0.1:9/' }),
    ],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'gone', evidence: [{ source: 'gone', quote: 'not here', value: 'here' }] },
      { id: 'scan', evidence: [{ source: 'scan', quote: '412 wells', value: '412' }] },
      { id: 'down', evidence: [{ source: 'down', quote: 'anything', value: 'any' }] },
    ],
  });
  assert.equal(status, 1);
  assert.deepEqual(verdicts(out), { rain: 'verified', gone: 'failed', scan: 'failed', down: 'failed' });
  assert.deepEqual(out.sources.map((s) => s.opens), [true, false, false, false]);
  assert.equal(out.sources[1].status, 404);
});

test('a computed value that does not match its recomputation fails', async () => {
  const { status, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'rise', value: '13.5%', calc: { expr: '(now - before) / before * 100', digits: 1 }, evidence: [
      { ...RAIN, value: '1,240', name: 'now' },
      { source: 'report', quote: 'up from 1,100 mm in 2023', value: '1,100', name: 'before' },
    ] }],
  });
  assert.equal(status, 1);
  assert.equal(verdicts(out).rise, 'failed');
  assert.equal(out.claims[0].calc.matches, false);
});

test('a claim with no evidence is unverified and the report does not pass', async () => {
  const { status, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'rain', evidence: [RAIN] }, { id: 'hunch' }],
  });
  assert.equal(status, 1);
  assert.equal(out.result, 'failed');
  assert.deepEqual(verdicts(out), { rain: 'verified', hunch: 'unverified' });
});

test('the same file gives the same result twice', async () => {
  const body = { sources: [source('report', '/report.html')], claims: [{ id: 'rain', evidence: [RAIN] }] };
  const [one, two] = [await run(body), await run(body)];
  assert.equal(one.stdout, two.stdout);
});

test('dates follow the source record: a local publication day, an inclusive period, a read time', async () => {
  // Published 00:30 on 12-13 in its own zone (UTC+9) and read ten minutes later, which is still 12-12 in UTC.
  const ok = await run({
    sources: [source('report', '/report.html', {
      published_on: '2026-12-13', period_start: '2024-06-30', period_end: '2024-06-30',
      read_at: '2026-12-12T15:40:00Z',
    })],
    claims: [{ id: 'rain', evidence: [RAIN] }],
  });
  assert.equal(ok.status, 0);

  const cases = {
    'year zero': { published_on: '0000-01-01' },
    'published as a timestamp': { published_on: '2025-03-14T00:00:00Z' },
    'no such date': { published_on: '2025-02-30' },
    'one end of a period': { period_end: null },
    'a period that ends first': { period_start: '2025-01-01' },
    'a read time without its offset': { read_at: '2026-12-10T09:30:00' },
    'no read time': { read_at: undefined },
    'the site address as the title': { title: base },
  };
  for (const [name, extra] of Object.entries(cases)) {
    const { status, out } = await run({ sources: [source('report', '/report.html', extra)], claims: [{ id: 'rain', evidence: [RAIN] }] });
    assert.equal(status, 2, name);
    assert.equal(out.result, 'invalid', name);
  }
});

test('evidence that cannot be checked as written is refused before any source opens', async () => {
  const cases = {
    'a value outside its quote': [{ ...RAIN, value: '1,100' }],
    'an unknown source': [{ ...RAIN, source: 'elsewhere' }],
    'a calculation over a name no evidence has': { calc: { expr: 'now * 2', digits: 0 }, value: '2480', evidence: [{ ...RAIN, value: '1,240', name: 'then' }] },
    'a calculation that is not arithmetic': { calc: { expr: 'now; process.exit()', digits: 0 }, value: '1', evidence: [{ ...RAIN, value: '1,240', name: 'now' }] },
    'a calculation over a value that is not a number': { calc: { expr: 'now', digits: 0 }, value: '1', evidence: [{ ...RAIN, name: 'now', value: 'mm' }] },
  };
  for (const [name, evidence] of Object.entries(cases)) {
    const claim = Array.isArray(evidence) ? { id: 'c', evidence } : { id: 'c', ...evidence };
    const { status, out } = await run({ sources: [source('report', '/report.html')], claims: [claim] });
    assert.equal(status, 2, name);
    assert.equal(out.result, 'invalid', name);
  }
});
