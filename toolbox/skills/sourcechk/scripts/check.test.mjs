import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { createServer, Socket } from 'node:net';
import { execFile } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { main } from './check.mjs';

const script = join(dirname(fileURLToPath(import.meta.url)), 'check.mjs');
const temps = [];

// Reads in these tests go only through the reader each test hands in. Any real connection or fetch
// from this process is counted, and there must be none.
const reached = [];
const connect = Socket.prototype.connect;
Socket.prototype.connect = function (...args) {
  reached.push(args[0]);
  return connect.apply(this, args);
};
const realFetch = globalThis.fetch;
globalThis.fetch = (url) => {
  reached.push(String(url));
  return realFetch(url);
};
after(() => {
  for (const dir of temps) rmSync(dir, { recursive: true, force: true });
  assert.deepEqual(reached, [], 'a test reached the network');
});

const SITE = 'https://reports.example';
// A made-up town report, with the figures split by tags and entities the way pages carry them.
const PAGES = {
  [`${SITE}/report.html`]: { status: 200, type: 'text/html; charset=utf-8', body:
    '<html><head><style>p{}</style><script>var total = "9,999 mm";</script></head><body>' +
    '<h1>Harbor Town Water Report</h1><p>Rainfall in 2024 was <b>1,240</b>&nbsp;mm, up from 1,100 mm in 2023.</p>' +
    '<p>Reservoir use fell to 61&#37; of capacity.</p></body></html>' },
  [`${SITE}/notes.txt`]: { status: 200, type: 'text/plain', body: 'Field notes.\nThe survey counted   412 wells\nacross the district.\n' },
  [`${SITE}/scan.pdf`]: { status: 200, type: 'application/pdf', body: '%PDF-1.7 412 wells' },
  [`${SITE}/moved`]: { status: 302, location: '/report.html' },
  [`${SITE}/hop1`]: { status: 301, location: `${SITE}/hop2` },
  [`${SITE}/hop2`]: { status: 307, location: '/hop3' },
  [`${SITE}/hop3`]: { status: 308, location: 'https://elsewhere.example/report.html' },
  [`${SITE}/to-unknown`]: { status: 302, location: 'https://unknown.example/report.html' },
  [`${SITE}/loop`]: { status: 302, location: '/loop' },
  [`${SITE}/nowhere`]: { status: 302 },
  'https://elsewhere.example/report.html': { status: 200, type: 'text/html', body: 'Rainfall in 2024 was 1,240 mm' },
  'https://unknown.example/report.html': { status: 200, type: 'text/html', body: 'Rainfall in 2024 was 1,240 mm' },
};

// A mock permission side, injected only here. It judges the first address and each redirect on its own
// (allowed hosts, or no answer), requests only what it allowed from PAGES, and records every step.
function reader({ allow = [SITE], unknown = [], judge } = {}) {
  const asked = [], judged = [], got = [];
  const decide = judge ?? ((url) => {
    const origin = new URL(url).origin;
    if (unknown.includes(origin)) return undefined;
    return allow.includes(origin) ? 'allow' : 'deny';
  });
  const read = async (url) => {
    asked.push(url);
    const hops = [];
    for (let at = url; ; ) {
      judged.push(at);
      let decision;
      try { decision = decide(at); } catch { decision = 'unknown'; }
      if (decision !== 'allow') {
        const outcome = decision === 'deny' ? 'deny' : 'unknown';
        hops.push({ url: at, decision: outcome });
        return { outcome, hops };
      }
      got.push(at);
      const page = PAGES[at] ?? { status: 404 };
      if (page.status === 'down') return { outcome: 'failed', reason: 'connection refused', hops: [...hops, { url: at, decision }] };
      hops.push({ url: at, decision, status: page.status });
      if ([301, 302, 303, 307, 308].includes(page.status)) {
        if (hops.length > 5) return { outcome: 'failed', reason: 'too many redirects', hops };
        if (!page.location) return { outcome: 'failed', reason: 'a redirect without a location', hops };
        at = new URL(page.location, at).href;
        continue;
      }
      if (page.status !== 200) return { outcome: 'failed', reason: `HTTP ${page.status}`, hops };
      return { outcome: 'read', type: page.type, body: page.body, hops };
    }
  };
  return Object.assign(read, { asked, judged, got });
}

// A report that lists each source of the file, for the tests about everything else.
const listing = (body) => (Array.isArray(body?.sources) ? body.sources : []).map((s) => {
  const period = typeof s?.period_start === 'string' ? `${s.period_start} to ${s.period_end}` : 'unknown';
  return `| ${s?.title} | ${s?.published_on ?? 'unknown'} | ${period} | ${String(s?.read_at).slice(0, 10)} |`;
}).join('\n');

function folder(body, report = listing(body)) {
  const dir = mkdtempSync(join(tmpdir(), 'sourcechk-'));
  temps.push(dir);
  writeFileSync(join(dir, 'sources.json'), JSON.stringify(body));
  writeFileSync(join(dir, 'report.md'), report);
  return dir;
}
const run = (body, read = reader(), report) => main([], { cwd: folder(body, report), read });

const source = (id, path, extra = {}) => ({
  id, title: `Harbor Town ${id}`, url: `${SITE}${path}`,
  published_on: '2025-03-14', period_start: '2024-01-01', period_end: '2024-12-31',
  read_at: '2026-12-10T09:30:00+09:00', ...extra,
});
const RAIN = { source: 'report', quote: 'Rainfall in 2024 was 1,240 mm', value: '1,240 mm' };
const RISE = [
  { ...RAIN, value: '1,240', name: 'now' },
  { source: 'report', quote: 'up from 1,100 mm in 2023', value: '1,100', name: 'before' },
];
const verdicts = (out) => Object.fromEntries(out.claims.map((c) => [c.id, c.verdict]));
const only = (id, path, extra) => ({ sources: [source(id, path, extra)], claims: [{ id: 'rain', evidence: [{ ...RAIN, source: id }] }] });

test('a report whose quotes and computed values hold passes', async () => {
  const { code, out } = await run({
    sources: [source('report', '/report.html'), source('notes', '/notes.txt', { published_on: null, period_start: null, period_end: null })],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'wells', evidence: [{ source: 'notes', quote: 'counted 412 wells across', value: '412 wells' }] },
      { id: 'rise', value: '12.7%', calc: { expr: '(now - before) / before * 100', digits: 1 }, evidence: RISE },
    ],
  });
  assert.equal(code, 0);
  assert.equal(out.result, 'passed');
  assert.deepEqual(verdicts(out), { rain: 'verified', wells: 'verified', rise: 'verified' });
  const [span] = out.claims[0].evidence.map((e) => e.span);
  assert.equal(span[1] - span[0], '1,240 mm'.length);
  assert.ok(Math.abs(out.claims[2].calc.computed - 12.727) < 0.001);
});

test('a quoted value the source does not hold fails its claim', async () => {
  const { code, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'wrong', evidence: [{ source: 'report', quote: 'Rainfall in 2024 was 1,420 mm', value: '1,420 mm' }] },
      { id: 'script', evidence: [{ source: 'report', quote: 'total = "9,999 mm"', value: '9,999 mm' }] },
    ],
  });
  assert.equal(code, 1);
  assert.equal(out.result, 'failed');
  assert.deepEqual(verdicts(out), { rain: 'verified', wrong: 'failed', script: 'failed' });
  assert.equal(out.claims[1].evidence[0].found, false);
});

test('text left in an unclosed script, style, comment or tag at the end of a page is not the page', async () => {
  const page = (body) => async () => ({ outcome: 'read', type: 'text/html', body });
  const open = {
    script: '<p>Visible report</p><script>Rainfall in 2024 was 1,240 mm',
    style: '<p>Visible report</p><STYLE type="text/css">Rainfall in 2024 was 1,240 mm',
    // A > inside the comment would end a tag, not the comment.
    comment: '<p>Visible report</p><!-- old figure > Rainfall in 2024 was 1,240 mm',
    tag: '<p>Visible report</p><a title="Rainfall in 2024 was 1,240 mm',
  };
  for (const [name, body] of Object.entries(open)) {
    const { code, out } = await run(only('report', '/report.html'), page(body));
    assert.equal(code, 1, name);
    assert.equal(out.claims[0].evidence[0].found, false, name);
  }
  const closed = '<script>var a = 1;</script><style>p{}</style><!-- note --><p>Rainfall in 2024 was <b>1,240</b> mm</p>';
  assert.equal((await run(only('report', '/report.html'), page(closed))).code, 0);
});

test('the page is the text a browser shows: quoted attributes, comments and CDATA are not, and a plain < is', async () => {
  const page = (body) => async () => ({ outcome: 'read', type: 'text/html', body });
  const found = async (body, quote, value) => {
    const { out } = await run({ sources: [source('report', '/report.html')], claims: [{ id: 'c', evidence: [{ source: 'report', quote, value }] }] }, page(body));
    return out.claims[0].evidence[0].found;
  };
  const markup = {
    'a > in a double-quoted attribute': '<p>Visible report</p><a title="old > Rainfall in 2024 was 1,240 mm">Details</a>',
    "a > in a single-quoted attribute": "<p>Visible report</p><a title='old > Rainfall in 2024 was 1,240 mm'>Details</a>",
    'a > in a closed comment': '<p>Visible report</p><!-- old > Rainfall in 2024 was 1,240 mm --><p>after</p>',
    'a > in a CDATA section': '<p>Visible report</p><![CDATA[ old > Rainfall in 2024 was 1,240 mm ]]><p>after</p>',
  };
  for (const [name, body] of Object.entries(markup)) {
    assert.equal(await found(body, 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), false, name);
    assert.equal(await found(body, body.includes('Details') ? 'Details' : 'after', body.includes('Details') ? 'Details' : 'after'), true, name);
  }
  assert.equal(await found('<!-- <script> --><p>Rainfall in 2024 was 1,240 mm</p>', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), true);
  // A character whose lowercase is longer must not shift where a comment is found.
  assert.equal(await found('<p>\u0130stanbul</p><!-- old > Rainfall in 2024 was 1,240 mm -->', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), false);
  assert.equal(await found('<P>Visible</P><SCRIPT>Rainfall in 2024 was 1,240 mm</SCRIPT><![cdata[ x > Rainfall in 2024 was 1,240 mm ]]>', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), false);
  assert.equal(await found('<p>Cost < 50 million, and 3<4</p>', 'Cost < 50 million, and 3<4', '50 million'), true);
  // An escaped tag is text the page shows, so it is decoded after the scan, never read as markup.
  assert.equal(await found('<p>Write &lt;b&gt;bold&lt;/b&gt; here</p>', 'Write <b>bold</b> here', 'bold'), true);
  // Names read from the page are never looked up on Object.prototype, and a tag name is read whole.
  assert.equal(await found('<constructor><p>Rainfall in 2024 was 1,240 mm</p></constructor>', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), true);
  assert.equal(await found('<p>See &constructor; and &toString; here</p>', 'See &constructor; and &toString; here', 'here'), true);
  assert.equal(await found('<p>See &constructor; here</p>', 'native code', 'native code'), false);
  assert.equal(await found('<script_note>x</script_note><p>Rainfall in 2024 was 1,240 mm</p>', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), true);
  // Inline formatting and comments leave their neighbors touching; any other tag keeps text apart.
  assert.equal(await found('<p>Revenue was <strong>1,240</strong>.5 million.</p>', 'Revenue was 1,240.5 million.', '1,240.5 million'), true);
  assert.equal(await found('<p>Revenue was <a href="x"><em>1,2</em></a><!-- note -->40 mm</p>', 'Revenue was 1,240 mm', '1,240 mm'), true);
  assert.equal(await found('<table><tr><td>Revenue was 1</td><td>240</td></tr></table>', 'Revenue was 1240', '1240'), false);
  assert.equal(await found('<p>Revenue was 10<sup>3</sup> units</p>', 'Revenue was 103 units', '103'), false);
  assert.equal(await found('<p>Revenue was 1<br>240</p>', 'Revenue was 1240', '1240'), false);
  // A stray end tag opens nothing: the text after it is still the page.
  assert.equal(await found('<p>Notes</p></script><p>Rainfall in 2024 was 1,240 mm</p>', 'Rainfall in 2024 was 1,240 mm', '1,240 mm'), true);
  // Named entities are the HTML 4 set, case-sensitive; the page shows the character, not its name.
  const money = '<p>Revenue was &pound;1,240 million in 2023&ndash;2024.</p>';
  assert.equal(await found(money, 'Revenue was \u00a31,240 million in 2023\u20132024.', '\u00a31,240 million'), true);
  assert.equal(await found(money, 'Revenue was &pound;1,240', '&pound;1,240'), false);
  assert.equal(await found('<p>&Delta; and &delta;, &AMP; &frac14;</p>', '\u0394 and \u03b4, & \u00bc', '\u0394'), true);
  assert.equal(await found('<p>&Delta; and &delta;</p>', '\u03b4 and \u03b4', '\u03b4'), false);
});

test('one letter written two ways matches, but a superscript or subscript digit is not a plain digit', async () => {
  const page = (body) => async () => ({ outcome: 'read', type: 'text/plain', body });
  const claim = (quote, value) => ({ sources: [source('report', '/notes.txt')], claims: [{ id: 'c', evidence: [{ source: 'report', quote, value }] }] });
  assert.equal((await run(claim('Population was 106 people.', '106'), page('Population was 10\u2076 people.'))).code, 1);
  assert.equal((await run(claim('Water use was H2O 3 units.', 'H2O'), page('Water use was H\u2082O 3 units.'))).code, 1);
  assert.equal((await run(claim('Caf\u00e9 sales were 40 units.', '40 units'), page('Cafe\u0301 sales were 40 units.'))).code, 0);
  assert.equal((await run(claim('Cafe\u0301 sales were 40 units.', '40 units'), page('Caf\u00e9 sales were 40 units.'))).code, 0);
});

test('a source that does not open fails the claims resting on it', async () => {
  PAGES[`${SITE}/down`] = { status: 'down' };
  const { code, out } = await run({
    sources: [source('report', '/moved'), source('gone', '/gone'), source('scan', '/scan.pdf'), source('down', '/down')],
    claims: [
      { id: 'rain', evidence: [RAIN] },
      { id: 'gone', evidence: [{ source: 'gone', quote: 'not here', value: 'here' }] },
      { id: 'scan', evidence: [{ source: 'scan', quote: '412 wells', value: '412' }] },
      { id: 'down', evidence: [{ source: 'down', quote: 'anything', value: 'any' }] },
    ],
  });
  delete PAGES[`${SITE}/down`];
  assert.equal(code, 1);
  assert.deepEqual(verdicts(out), { rain: 'verified', gone: 'failed', scan: 'failed', down: 'failed' });
  assert.deepEqual(out.sources.map((s) => s.opens), [true, false, false, false]);
  assert.equal(out.sources[1].reason, 'did not open: HTTP 404');
});

test('a computed value that does not match its recomputation fails', async () => {
  const { code, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'rise', value: '13.5%', calc: { expr: '(now - before) / before * 100', digits: 1 }, evidence: RISE }],
  });
  assert.equal(code, 1);
  assert.equal(verdicts(out).rise, 'failed');
  assert.equal(out.claims[0].calc.matches, false);
});

test('a computed value is compared at the decimal places it is stated to, at any precision', async () => {
  const at = (expr, value, digits) => ({ id: `${expr} ~ ${value} @${digits}`, value, calc: { expr, digits }, evidence: RISE });
  const { out } = await run({
    sources: [source('report', '/report.html')],
    claims: [
      at('now / 1240', '1.000000000900', 12),
      at('now / 1240', '1.000000000001', 12),
      at('now / 1240', '1.000000001', 9),
      at('now * 0 + 0.1 + 0.2', '0.3', 12),
      at('now * 0 + 1.005', '1.01', 2),
      at('now / 1240', '1.0000000000005', 12),
    ],
  });
  assert.deepEqual(out.claims.map((c) => c.calc.matches), [false, false, false, true, true, true]);
});

test('values are compared exactly, past the integers a float holds and at every stated place', async () => {
  const page = (body) => async () => ({ outcome: 'read', type: 'text/plain', body });
  const at = (a, expr, value, digits) => ({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'c', value, calc: { expr, digits }, evidence: [{ source: 'report', quote: `figure ${a} end`, value: a, name: 'a' }] }],
  });
  const matches = async (a, expr, value, digits) => (await run(at(a, expr, value, digits), page(`figure ${a} end`))).out.claims[0].calc.matches;
  assert.equal(await matches('9007199254740992', 'a', '9007199254740993', 0), false);
  assert.equal(await matches('10000000000.000001', 'a', '10000000000.000000', 6), false);
  assert.equal(await matches('10000000000.0000006', 'a', '10000000000.000001', 6), true);
  assert.equal(await matches('999999999999999', 'a * 100 + 1', '99999999999999901', 0), true);
  assert.equal(await matches('999999999999999', 'a * 100 + 1', '99999999999999902', 0), false);
});

test('arithmetic that grows past what the check computes is refused, and does not hang', async () => {
  const { code, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'c', value: '0', calc: { expr: 'now' + ' / 3'.repeat(3000), digits: 0 }, evidence: RISE }],
  });
  assert.equal(code, 2);
  assert.match(out.problems[0], /grows past/);
});

test('a claim with no evidence is unverified and the report does not pass', async () => {
  const { code, out } = await run({
    sources: [source('report', '/report.html')],
    claims: [{ id: 'rain', evidence: [RAIN] }, { id: 'hunch' }],
  });
  assert.equal(code, 1);
  assert.deepEqual(verdicts(out), { rain: 'verified', hunch: 'unverified' });
});

// A key claim resting on two sources that hold the same figure, with field notes read against it.
const keyClaim = ({ first = {}, second = {}, counter = {} } = {}) => ({
  sources: [
    source('report', '/report.html', { origin: 'Harbor Town', ...first }),
    source('copy', '/moved', { origin: 'River Office', ...second }),
    source('notes', '/notes.txt'),
  ],
  claims: [{
    id: 'rain', key: true, evidence: [RAIN, { ...RAIN, source: 'copy' }],
    counter: { search: 'Harbor Town 2024 rainfall wrong', read: ['notes'], holds: true, ...counter },
  }],
});

test('a key claim stands on two origins or a first-hand source, and on a counter-search that did not refute it', async () => {
  const same = { origin: ' harbor  town' };
  for (const [body, reasons] of [
    [keyClaim(), []],
    [keyClaim({ second: same }), ['its sources share one origin, and none is first-hand']],
    [keyClaim({ first: { first_hand: true }, second: same }), []],
    [keyClaim({ counter: { holds: false } }), ['its counter-search refuted it']],
  ]) {
    const { code, out } = await run(body);
    assert.deepEqual([code, out.claims[0].reasons], [reasons.length ? 1 : 0, reasons]);
  }
  const unopened = keyClaim();
  unopened.sources[2].url = `${SITE}/gone`;
  const { code, out } = await run(unopened);
  assert.deepEqual([code, out.claims[0].reasons], [1, ['the counter-search source notes did not open']]);
});

test('a key claim without an origin or a counter-search of its own is refused', async () => {
  for (const [body, problem] of [
    [keyClaim({ first: { origin: undefined } }), 'rain: rests on "report", which needs an "origin"'],
    [keyClaim({ counter: { search: ' ' } }), 'rain: a key claim needs a "counter" with "search", "read" and "holds"'],
    [keyClaim({ counter: { read: [] } }), 'rain: "counter.read" needs a source the claim does not rest on'],
    [keyClaim({ counter: { read: ['report'] } }), 'rain: "counter.read" needs a source the claim does not rest on'],
    [keyClaim({ counter: { read: ['notes', 'lost'] } }), 'rain: "counter.read" names "lost", which is not in "sources"'],
  ]) {
    const { code, out } = await run(body);
    assert.deepEqual([code, out.problems], [2, [problem]]);
  }
});

test('ids are labels: __proto__ and constructor work like any other', async () => {
  const { code, out } = await run({
    sources: [source('__proto__', '/report.html'), source('constructor', '/notes.txt')],
    claims: [
      { id: '__proto__', evidence: [{ ...RAIN, source: '__proto__' }] },
      { id: 'constructor', value: '1240', calc: { expr: 'constructor', digits: 0 }, evidence: [{ ...RAIN, source: 'constructor', quote: 'counted 412 wells', value: '412', name: 'constructor' }] },
    ],
  });
  assert.equal(code, 1);
  assert.deepEqual(out.claims.map((c) => [c.id, c.verdict]), [['__proto__', 'verified'], ['constructor', 'failed']]);
  assert.deepEqual(out.claims[1].calc, { claimed: 1240, computed: 412, matches: false });
});

test('the same file gives the same result twice', async () => {
  const body = { sources: [source('report', '/moved'), source('notes', '/notes.txt')], claims: [{ id: 'rain', evidence: [RAIN] }] };
  const [one, two] = [await run(body), await run(body)];
  assert.equal(JSON.stringify(one), JSON.stringify(two));
});

test('dates follow the source record: a local publication day, an inclusive period, a read time', async () => {
  // Published 00:30 on 12-13 in its own zone (UTC+9) and read ten minutes later, which is still 12-12 in UTC.
  const ok = await run(only('report', '/report.html', {
    published_on: '2026-12-13', period_start: '2024-06-30', period_end: '2024-06-30', read_at: '2026-12-12T15:40:00Z',
  }));
  assert.equal(ok.code, 0);

  const cases = {
    'year zero': { published_on: '0000-01-01' },
    'published as a timestamp': { published_on: '2025-03-14T00:00:00Z' },
    'no such date': { published_on: '2025-02-30' },
    'one end of a period': { period_end: null },
    'a period that ends first': { period_start: '2025-01-01' },
    'a read time without its offset': { read_at: '2026-12-10T09:30:00' },
    'no read time': { read_at: undefined },
    'the site address as the title': { title: SITE },
    'a read time on a day that does not exist': { read_at: '2026-02-30T09:30:00Z' },
    'an address given as a list': { url: [`${SITE}/report.html`] },
    'a period start given as a list': { period_start: ['2024-01-01'] },
    'a period start given as an object': { period_start: { toString: null } },
  };
  for (const [name, extra] of Object.entries(cases)) {
    const read = reader();
    const { code, out } = await run(only('report', '/report.html', extra), read);
    assert.equal(code, 2, name);
    assert.equal(out.result, 'invalid', name);
    assert.deepEqual(read.asked, [], name);
  }
});

test('the report lists every source with its three times, an unknown one as unknown', async () => {
  const body = {
    sources: [
      source('report', '/report.html', { title: 'Rain | Harbor Town' }),
      source('notes', '/notes.txt', { published_on: null, period_start: null, period_end: null }),
    ],
    claims: [{ id: 'rain', evidence: [RAIN] }],
  };
  const dated = '| Rain \\| Harbor Town | 2025-03-14 | 2024-01-01 to 2024-12-31 | 2026-12-10 |';
  const undated = '| Harbor Town notes | unknown | unknown | 2026-12-10 |';
  const head = '| Source | Published | Covers | Read |\n| --- | --- | --- | --- |';
  assert.equal((await run(body, reader(), [head, dated, undated].join('\n'))).code, 0);

  const wrong = {
    'no row for the undated source': [[dated], 'notes', undated],
    'the read day given as the publication date': [[dated, '| Harbor Town notes | 2026-12-10 | unknown | 2026-12-10 |'], 'notes', undated],
    'an unknown time left empty': [[dated, '| Harbor Town notes | | | 2026-12-10 |'], 'notes', undated],
    'no covered period': [['| Rain \\| Harbor Town | 2025-03-14 | unknown | 2026-12-10 |', undated], 'report', dated],
  };
  for (const [name, [rows, id, needed]] of Object.entries(wrong)) {
    const read = reader();
    const { code, out } = await run(body, read, [head, ...rows].join('\n'));
    assert.equal(code, 2, name);
    assert.equal(out.problems.length, 1, name);
    assert.ok(out.problems[0].startsWith(`${id}: `) && out.problems[0].endsWith(needed), out.problems[0]);
    assert.deepEqual(read.asked, [], name);
  }
});

test('evidence that cannot be checked as written is refused before any address is judged', async () => {
  const cases = {
    'a value outside its quote': [{ ...RAIN, value: '1,100' }],
    'an unknown source': [{ ...RAIN, source: 'elsewhere' }],
    'a calculation over a name no evidence has': { calc: { expr: 'now * 2', digits: 0 }, value: '2480', evidence: [{ ...RAIN, value: '1,240', name: 'then' }] },
    'a calculation that is not arithmetic': { calc: { expr: 'now; process.exit()', digits: 0 }, value: '1', evidence: [{ ...RAIN, value: '1,240', name: 'now' }] },
    'no claim at all': null,
    'evidence written as null': { evidence: null },
    'a source named by an object': [{ ...RAIN, source: { toString: null } }],
    'a calculation written as null': { calc: null, value: '1', evidence: RISE },
    'a stated value past the largest number': { calc: { expr: 'now', digits: 0 }, value: '1' + '0'.repeat(400), evidence: RISE },
    'a calculation that divides by zero': { calc: { expr: 'now / (before - before)', digits: 0 }, value: '1', evidence: RISE },
    'a calculation past the largest number': { calc: { expr: 'now * 1' + '0'.repeat(400), digits: 0 }, value: '1', evidence: RISE },
    'a calculation over a value that is not a number': { calc: { expr: 'now', digits: 0 }, value: '1', evidence: [{ ...RAIN, name: 'now', value: 'mm' }] },
  };
  for (const [name, evidence] of Object.entries(cases)) {
    const read = reader();
    const claims = evidence === null ? [] : [Array.isArray(evidence) ? { id: 'c', evidence } : { id: 'c', ...evidence }];
    const { code, out } = await run({ sources: [source('report', '/report.html')], claims }, read);
    assert.equal(code, 2, name);
    assert.equal(out.result, 'invalid', name);
    assert.deepEqual(read.asked, [], name);
  }
});

test('the checker asks the permission side once per source and a refused hop is never requested', async () => {
  const hop = (url, decision, status) => (status === undefined ? { url, decision } : { url, decision, status });

  // Allowed, then a redirect to a host that is not.
  let read = reader();
  let { code, out } = await run(only('r', '/hop3'), read);
  assert.equal(code, 1);
  assert.deepEqual(read.got, [`${SITE}/hop3`]);
  assert.deepEqual(out.sources[0].hops, [hop(`${SITE}/hop3`, 'allow', 308), hop('https://elsewhere.example/report.html', 'deny')]);

  // Allowed, then a redirect the judge has no answer for, or fails on.
  read = reader({ unknown: ['https://unknown.example'] });
  ({ out } = await run(only('r', '/to-unknown'), read));
  assert.deepEqual(read.got, [`${SITE}/to-unknown`]);
  assert.equal(out.sources[0].hops.at(-1).decision, 'unknown');
  read = reader({ judge: (url) => { if (url.startsWith('https://unknown.example')) throw new Error('no answer'); return 'allow'; } });
  ({ out } = await run(only('r', '/to-unknown'), read));
  assert.deepEqual(read.got, [`${SITE}/to-unknown`]);
  assert.equal(out.sources[0].opens, false);

  // Three allowed hops on one host, then a refused one.
  read = reader();
  ({ out } = await run(only('r', '/hop1'), read));
  assert.deepEqual(read.got, [`${SITE}/hop1`, `${SITE}/hop2`, `${SITE}/hop3`]);
  assert.deepEqual(read.judged, [...read.got, 'https://elsewhere.example/report.html']);
  assert.equal(out.sources[0].reason, 'reading this address is not approved');

  // Every hop allowed: each is judged before it is requested, and the source opens.
  read = reader({ allow: [SITE, 'https://elsewhere.example'] });
  ({ code, out } = await run(only('r', '/hop1'), read));
  assert.equal(code, 0);
  const chain = [`${SITE}/hop1`, `${SITE}/hop2`, `${SITE}/hop3`, 'https://elsewhere.example/report.html'];
  assert.deepEqual([read.judged, read.got], [chain, chain]);
  assert.deepEqual(out.sources[0].hops.map((h) => h.status), [301, 307, 308, 200]);

  // A redirect loop and a redirect with no location stop.
  read = reader();
  ({ out } = await run({ sources: [source('loop', '/loop'), source('nowhere', '/nowhere')], claims: [{ id: 'c', evidence: [{ ...RAIN, source: 'loop' }] }] }, read));
  assert.deepEqual(out.sources.map((s) => s.reason), ['did not open: too many redirects', 'did not open: a redirect without a location']);
  assert.equal(read.got.filter((u) => u.endsWith('/loop')).length, 6);
  assert.deepEqual(read.asked, [`${SITE}/loop`, `${SITE}/nowhere`]);
});

test('only the final allowed original counts: a body sent with a refusal or a failure is never evidence', async () => {
  const page = PAGES[`${SITE}/report.html`];
  for (const outcome of ['deny', 'unknown', 'failed']) {
    const read = async () => ({ outcome, type: page.type, body: page.body, reason: 'blocked after a redirect' });
    const { code, out } = await run(only('report', '/report.html'), read);
    assert.equal(code, 1, outcome);
    assert.equal(out.claims[0].evidence[0].found, false, outcome);
  }
});

test('a read path that rejects or throws with no error object leaves the source unopened', async () => {
  const reads = {
    'rejects with null': async () => Promise.reject(null),
    'rejects with undefined': async () => Promise.reject(undefined),
    'throws null': () => { throw null; },
    'throws undefined': () => { throw undefined; },
  };
  for (const [name, read] of Object.entries(reads)) {
    const { code, out } = await run(only('report', '/report.html'), read);
    assert.equal(code, 1, name);
    assert.equal(out.sources[0].opens, false, name);
    assert.equal(out.sources[0].reason, 'did not open: no reason given', name);
    assert.equal(out.claims[0].verdict, 'failed', name);
  }
});

test('a permission side that fails or answers nothing usable leaves the source unopened', async () => {
  for (const read of [async () => { throw new Error('gate down'); }, async () => undefined, async () => ({ outcome: 'allow' }), async () => ({ outcome: 'read' })]) {
    const { code, out } = await run(only('report', '/report.html'), read);
    assert.equal(code, 1);
    assert.equal(out.sources[0].opens, false);
  }
});

function cli(cwd, ...args) {
  return new Promise((done) => {
    execFile(process.execPath, [script, ...args], { cwd }, (err, stdout) => done({ code: err ? err.code : 0, out: JSON.parse(stdout) }));
  });
}

test('run as a command, it has no approved read path: every source is refused and nothing is reached', async () => {
  let hits = 0;
  const server = createServer((sock) => { hits++; sock.destroy(); });
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  const local = `http://127.0.0.1:${server.address().port}`;
  const dir = folder({
    sources: [source('report', '/report.html', { url: `${local}/report.html`, title: 'Harbor Town Water Report' })],
    claims: [{ id: 'rain', evidence: [RAIN] }],
  });
  const { code, out } = await cli(dir);
  server.close();
  assert.equal(code, 1);
  assert.equal(hits, 0);
  assert.equal(out.sources[0].reason, 'reading this address is not approved');
});

test('run as a command, a value of the wrong type ends with an invalid result, not a crash', async () => {
  const dir = folder(only('report', '/report.html', { period_start: { toString: null } }));
  const { code, out } = await cli(dir);
  assert.equal(code, 2);
  assert.equal(out.result, 'invalid');
});

test('run as a command, it takes no arguments and needs sources.json in its folder', async () => {
  const dir = folder(only('report', '/report.html'));
  assert.equal((await cli(dir)).code, 1);
  assert.equal((await cli(dir, 'other.json')).code, 2);
  const empty = mkdtempSync(join(tmpdir(), 'sourcechk-'));
  temps.push(empty);
  const { code, out } = await cli(empty);
  assert.equal(code, 2);
  assert.match(out.problems[0], /sources\.json/);
});
