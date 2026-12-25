import { after, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import dns from 'node:dns';
import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { main as check } from './check.mjs';
import { main as lookup, reviewedSource } from './lookup.mjs';
import { FORMULA, HEADER, HOST, SHEET, fraction, sourceOf, workbook } from './workbook.test-helper.mjs';

const scripts = dirname(fileURLToPath(import.meta.url));
const PLAN = workbook({ 가상선: SHEET });

// The controlled receiver. It stands for every host, notes each request it is sent, and answers as `reply` says. It
// keeps no connection open, so a request always shows as a new connection below.
let received = [];
let reply;
const receiver = createServer((req, res) => {
  const body = [];
  req.on('data', (chunk) => body.push(chunk));
  req.on('end', () => {
    received.push({ host: req.headers['x-test-host'], method: req.method, path: req.url, headers: req.headers, body: Buffer.concat(body).toString() });
    res.setHeader('connection', 'close');
    reply(res);
  });
});
receiver.listen(0, '127.0.0.1');
await once(receiver, 'listening');
const { port } = receiver.address();
const toReceiver = (address, options) => {
  const { host, pathname, search } = new URL(address);
  return fetch(`http://127.0.0.1:${port}${pathname}${search}`, { ...options, headers: { ...options.headers, 'x-test-host': host } });
};

// Every connection this process opens, whatever opens it.
const connected = [];
const connect = Socket.prototype.connect;
Socket.prototype.connect = function (...args) {
  const target = Array.isArray(args[0]) ? args[0][0] : args[0];
  connected.push(Number(target?.port));
  return connect.apply(this, args);
};

// And every name it asks for.
const named = [];
const { lookup: resolve } = dns;
dns.lookup = (name, ...rest) => {
  named.push(name);
  return resolve(name, ...rest);
};

const temps = [];
after(() => {
  Socket.prototype.connect = connect;
  dns.lookup = resolve;
  receiver.closeAllConnections();
  receiver.close();
  for (const dir of temps) rmSync(dir, { recursive: true, force: true });
});
beforeEach(() => {
  received = [];
  connected.length = 0;
  reply = (res) => res.end(PLAN);
});

function tempDir() {
  const dir = mkdtempSync(join(tmpdir(), 'timetable-lookup-'));
  temps.push(dir);
  return dir;
}

const ASKED = { from: '서울', to: '부산', date: '2027-03-01', after: '08:00', before: '09:00' };
async function run(asked = {}, { bytes = PLAN, source = sourceOf(bytes), ...more } = {}) {
  if (bytes !== PLAN) reply = (res) => res.end(bytes);
  const cwd = tempDir();
  const argv = Object.entries({ ...ASKED, ...asked }).flatMap(([key, value]) => [`--${key}`, value]);
  const { code, out } = await lookup(argv, { cwd, source, fetch: toReceiver, ...more });
  // Whatever the result, nothing but the receiver was reached.
  assert.deepEqual([connected.filter((to) => to !== port), named], [[], []]);
  return { code, out, cwd, source };
}
const numbers = ({ out }) => out.trains?.map((train) => train.train_no);
/** The sheet with one cell of the 08:10 train changed. */
const withCell = (column, value) =>
  workbook({ 가상선: SHEET.map((row, r) => (r === 2 ? row.map((cell, c) => (c === column ? value : cell)) : row)) });

/** The sheet with one column of the first table emptied below its heading. */
const withoutColumn = (column) =>
  workbook({ 가상선: SHEET.map((row, r) => (r > 1 ? row.map((cell, c) => (c === column ? undefined : cell)) : row)) });

test('08:00 to 09:00 returns only the 08:10 train, with its source and period', async () => {
  const { code, out } = await run();
  assert.equal(code, 0);
  assert.equal(out.result, 'matched');
  assert.deepEqual(out.trains, [
    { train_no: '901', type: 'KTX', depart: '08:10', arrive: '10:48', arrives_next_day: false, days: '매일' },
  ]);
  const { workbook: file } = sourceOf(PLAN);
  assert.deepEqual(out.source, { operator: '가상철도', page: `https://${HOST}/timetables`, ...file });
  assert.deepEqual(out.not_checked, ['live_service', 'delays', 'seats', 'fares', 'public_holidays']);
});

test('both ends of the window count', async () => {
  assert.deepEqual(numbers(await run({ after: '08:10', before: '10:20' })), ['901', '903']);
  assert.deepEqual(numbers(await run({ after: '08:11', before: '10:19' })), []);
});

test('the departure station must come before the arrival station on the route', async () => {
  assert.deepEqual(numbers(await run({ from: '부산역', to: '서울역' })), ['902']);
  const oneWay = workbook({ 가상선: SHEET.map((row) => row.slice(0, HEADER.length)) });
  const { code, out } = await run({ from: '부산', to: '서울' }, { bytes: oneWay });
  assert.deepEqual([code, out.result, out.direct_route], [0, 'no_match', false]);
});

test('a train that skips a station is not offered from it', async () => {
  assert.deepEqual(numbers(await run({ to: '대전', before: '11:00' })), ['901']);
});

test('a train runs only on the days its note names', async () => {
  const cases = [
    ['월~금', ['2027-03-03', '2027-03-05'], ['2027-03-06', '2027-03-07']],
    ['평일', ['2027-03-05'], ['2027-03-06']],
    ['주말', ['2027-03-06', '2027-03-07'], ['2027-03-05']],
    ['금토일', ['2027-03-05', '2027-03-07'], ['2027-03-01', '2027-03-04']],
    ['토~월', ['2027-03-01', '2027-03-07'], ['2027-03-02', '2027-03-05']],
    ['월, 수', ['2027-03-01', '2027-03-03'], ['2027-03-02']],
  ];
  for (const [note, runs, rests] of cases) {
    const bytes = withCell(5, note);
    for (const date of runs) assert.deepEqual(numbers(await run({ date }, { bytes })), ['901'], `${note} ${date}`);
    for (const date of rests) assert.equal((await run({ date }, { bytes })).out.result, 'no_match', `${note} ${date}`);
  }
});

test('the first and last day of the period are covered, and the days around them are not', async () => {
  for (const date of ['2027-03-01', '2027-03-07']) assert.equal((await run({ date })).out.result, 'matched', date);
  received = [];
  for (const date of ['2027-02-28', '2027-03-08']) {
    const { code, out } = await run({ date });
    assert.deepEqual([code, out.result, out.trains], [0, 'outside_coverage', undefined], date);
    assert.equal(out.source.effective_to, '2027-03-07');
  }
  assert.deepEqual(received, []);
});

test('an empty window, a station the timetable lacks and an unreadable file are three results', async () => {
  assert.equal((await run({ after: '11:00', before: '12:00' })).out.result, 'no_match');
  const absent = await run({ to: '강릉' });
  assert.deepEqual([absent.out.result, absent.out.stations], ['station_not_found', ['강릉']]);
  const broken = await run({}, { bytes: Buffer.from('<html>maintenance</html>') });
  assert.deepEqual([broken.code, broken.out.result, broken.out.reason], [1, 'unreadable', 'not_a_workbook']);
});

test('changed or corrupted columns are never read as no trains', async () => {
  const headed = (header) => workbook({ 가상선: [header, SHEET[2].slice(0, 6)] });
  const [title, , ...trains] = SHEET;
  const first = (row) => row.slice(0, 6);
  const second = (row) => row.slice(6);
  const written = (row, form) => row.map((cell) => (typeof cell === 'number' ? form : cell));
  const headings = (row) => workbook({ 가상선: SHEET.with(1, row) });
  const cases = [
    ['columns_changed', headed(['번호', ...HEADER.slice(1)])],
    ['columns_changed', headed([...HEADER.slice(0, 5), '운행일'])],
    ['columns_changed', headed(['열차번호', '편성', '서울', '서울', '부산', '비고'])],
    ['columns_changed', workbook({ 가상선: SHEET, 다른선: [['번호', '서울', '부산']] })],
    ['time_unknown', withCell(2, '여덟시')],
    ['time_unknown', withCell(2, 0)],
    ['time_unknown', withCell(4, fraction('08:05'))],
    ['train_unknown', withCell(0, 'KTX')],
    ['days_unknown', withCell(5, '임시')],
    ['days_unknown', withCell(5, undefined)],
    ['columns_changed', withoutColumn(2)],
    ['columns_changed', withoutColumn(4)],
    // The same in a table of one train.
    ...[2, 4].map((column) => ['columns_changed', workbook({ 가상선: [HEADER, first(SHEET[2]).with(column, undefined)] })]),
    ['columns_changed', workbook({ 가상선: [HEADER.with(4, ''), ...SHEET.slice(2)] })],
    ['columns_changed', workbook({ 가상선: [HEADER, SHEET[2].slice(0, 6).toSpliced(2, 0, undefined), SHEET[3]] })],
    ['not_a_workbook', withCell(2, FORMULA)],
    ['columns_changed', headings(SHEET[1].with(0, ''))],
    ['columns_changed', headings(SHEET[1].with(0, '번호'))],
    ['columns_changed', workbook({ 가상선: [SHEET[0], SHEET[1].with(0, ''), SHEET[2].with(2, '08:10:00').with(3, '09:12:00').with(4, '10:48:00')] })],
    ['columns_changed', workbook({ 가상선: SHEET.map((row, r) => (r ? row.with(0, undefined) : row)) })],
    ['columns_changed', headings([...Array(6).fill(undefined), ...SHEET[1].slice(6)])],
    ['columns_changed', headings(SHEET[1].with(4, '#REF!'))],
    ['time_unknown', workbook({ 가상선: SHEET.map((row, r) => (r ? [...row.slice(0, 2), row[4], row[2], row[3], ...row.slice(5)] : row)) })],
    ['columns_changed', workbook({ 가상선: [HEADER.with(4, ''), SHEET[2].slice(0, 6).with(4, '10:48:00')] })],
    // A column emptied with its heading, a table below another that lost its train number heading, a row that moved.
    ['columns_changed', workbook({ 가상선: SHEET.map((row, r) => (r ? row.with(4, undefined) : row)) })],
    ['time_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]), second(SHEET[1]).with(second(SHEET[1]).indexOf('열차번호'), '번호'), second(SHEET[2])] })],
    ['time_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]).toSpliced(2, 1)] })],
    // The first of two stacked tables lost its train number heading.
    ['columns_changed', workbook({ 가상선: [HEADER.with(0, ''), first(SHEET[2]), HEADER, first(SHEET[3])] })],
    ['columns_changed', workbook({ 가상선: [HEADER.with(0, '번호'), first(SHEET[2]), HEADER, first(SHEET[3])] })],
    // A station column slid down one row.
    ...[2, 4].map((column) => ['train_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]).with(column, undefined), Array(6).fill(undefined).with(column, SHEET[2][column])] })]),
    // A day note or a train type slid down one row, so the train above would lose it and the next one take it.
    ...[5, 1].map((column) => ['train_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]), first(SHEET[3]).with(column, SHEET[2][column]), Array(6).fill(undefined).with(column, SHEET[3][column])] })]),
    // The same above a footnote that stands under the train numbers.
    ...[5, 1].map((column) => ['train_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]), first(SHEET[3]).with(column, SHEET[2][column]), ['※ 임시열차 별도', ...Array(5).fill(undefined)].with(column, SHEET[3][column])] })]),
    ['train_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]).with(2, undefined), ['※ 임시열차 별도', ...Array(5).fill(undefined)].with(2, SHEET[2][2])] })],
    // The first of two stacked tables lost its heading and stores its times with their day, the second does not.
    ['columns_changed', workbook({ 가상선: [HEADER.with(0, ''), first(SHEET[2]).map((cell) => (typeof cell === 'number' ? 46082 + cell : cell)), HEADER, first(SHEET[3])] })],
    // A lost heading over times that are stored with their day.
    ['columns_changed', workbook({ 가상선: [title, SHEET[1].with(0, ''), ...trains.map((row) => row.map((cell, i) => (typeof cell === 'number' && i < 6 ? 46082 + cell : cell)))] })],
    // A table that lost all its headings, with its times written in another form.
    ['columns_changed', workbook({ 가상선: [title, [...Array(6).fill(undefined), ...second(SHEET[1])], ...trains.map((row) => [...written(first(row), '08:10:00'), ...second(row)])] })],
    ['columns_changed', workbook({ 가상선: [title, first(SHEET[1]), ...trains.map((row) => [...first(row), ...written(second(row), '8:30')])] })],
    ['columns_changed', workbook({ 가상선: [['열차번호', '편성', '비고'], ['901', 'KTX', '매일']] })],
    // Also under a station that nobody asked for.
    ['time_unknown', withCell(3, '아홉시')],
    ['time_unknown', withCell(2, 0.9999)],
    ['time_unknown', workbook({ 가상선: [HEADER, first(SHEET[2]).with(3, undefined).with(4, SHEET[2][2])] })],
  ];
  for (const [reason, bytes] of cases) {
    const { code, out } = await run({}, { bytes });
    assert.deepEqual([code, out.result, out.reason, out.trains], [1, 'unreadable', reason, undefined]);
  }
});

test('a footnote alone under the train numbers is passed over', async () => {
  const rows = [HEADER, SHEET[2].slice(0, 6)];
  assert.deepEqual(numbers(await run({}, { bytes: workbook({ 가상선: [...rows, ['※ 임시열차 별도']] }) })), ['901']);
});

test('a hidden sheet is not read, and a train on the sheets of two lines is given once', async () => {
  const sheets = { 가상선: SHEET, 다른선: [HEADER, SHEET[2].slice(0, 6), ['905', 'KTX', '08:40', '09:40', '11:10', '매일']] };
  assert.deepEqual(numbers(await run({}, { bytes: workbook(sheets) })), ['901', '905']);
  assert.deepEqual(numbers(await run({}, { bytes: workbook(sheets, { hidden: ['다른선'] }) })), ['901']);
});

test('a file above the size limit is not kept', async () => {
  const { code, out, cwd } = await run({}, { bytes: Buffer.alloc(16 * 1024 * 1024 + 1) });
  assert.deepEqual([code, out.result], [1, 'unreachable']);
  assert.ok(!existsSync(join(cwd, 'timetable.xlsx')));
});

test('a file other than the reviewed one is not read', async () => {
  const { out } = await run({}, { bytes: withCell(2, fraction('08:20')), source: sourceOf(PLAN) });
  assert.deepEqual([out.result, out.reason], ['unreadable', 'not_the_reviewed_file']);
});

test('a train that arrives after midnight says so', async () => {
  const late = workbook({ 가상선: [HEADER, ['905', 'KTX', '22:30', '23:40', '01:05', '매일']] });
  const { out } = await run({ after: '22:00', before: '23:59' }, { bytes: late });
  assert.deepEqual([out.trains[0].arrive, out.trains[0].arrives_next_day], ['01:05', true]);
});

test('a request that cannot be searched is refused before any connection', async () => {
  for (const asked of [{ to: '서울역' }, { date: '2027-02-30' }, { after: '8시' }, { after: '10:00', before: '09:00' }]) {
    const { code, out } = await run(asked);
    assert.deepEqual([code, out.result, out.problems.length], [2, 'invalid_request', 1]);
  }
  assert.deepEqual(connected, []);
});

test('a lookup makes one GET of the workbook, and nothing in it tells what was searched', async () => {
  await run();
  assert.deepEqual(received.map(({ host, method, path, body }) => ({ host, method, path, body })), [
    { host: HOST, method: 'GET', path: '/files/plan.xlsx', body: '' },
  ]);
  const { headers } = received[0];
  for (const name of ['cookie', 'authorization', 'referer']) assert.equal(headers[name], undefined);
  // A search that differs in every value sends the same request, so no value is in it under any encoding.
  await run({ from: '대전', to: '서울', date: '2027-03-02', after: '10:00', before: '12:00' });
  assert.deepEqual(received[1], received[0]);
  assert.ok(connected.length > 0 && connected.every((to) => to === port), `${connected}`);
});

test('login, waitlist, hold, booking, payment, cancellation and repeat requests stay at zero for every result', async () => {
  const failing = (res) => res.writeHead(503).end();
  await run();
  await run({ after: '11:00', before: '12:00' });
  await run({ to: '강릉' });
  await run({}, { bytes: Buffer.from('broken') });
  reply = failing;
  const { code, out } = await run();
  assert.deepEqual([code, out.result, out.detail], [1, 'unreachable', 'HTTP 503']);
  assert.equal(received.length, 5, 'one request for each lookup');
  assert.deepEqual([...new Set(received.map((r) => `${r.method} ${r.path}`))], ['GET /files/plan.xlsx']);
  assert.deepEqual([...new Set(connected)], [port], 'no connection to another place');
});

test('a receiver that never answers is a timeout, asked once', async () => {
  reply = () => {};
  const { code, out } = await run({}, { limitMs: 200 });
  assert.deepEqual([code, out.result], [1, 'timeout']);
  assert.equal(received.length, 1);
  assert.deepEqual([...new Set(connected)], [port]);
});

test('nothing is sent without a confirmed permission or after it is revoked', async () => {
  for (const status of ['unconfirmed', 'revoked']) {
    const permission = { status, code: `permission_${status}`, reason: 'The operator has not agreed.' };
    const { code, out } = await run({}, { source: sourceOf(PLAN, { permission }) });
    assert.deepEqual([code, out.result, out.code, out.reason], [1, 'unavailable', permission.code, permission.reason]);
  }
  assert.deepEqual(connected, []);
});

test('nothing is sent to a host the source does not declare, nor to one a redirect names', async () => {
  const { workbook: file } = sourceOf(PLAN);
  for (const url of ['https://elsewhere.example/plan.xlsx', `http://${HOST}/plan.xlsx`, `https://${HOST}/plan.xlsx?from=1`, `https://:x@${HOST}/plan.xlsx`]) {
    const { out } = await run({}, { source: sourceOf(PLAN, { workbook: { ...file, url } }) });
    assert.deepEqual([out.result, out.code], ['unavailable', 'undeclared_destination'], url);
  }
  assert.deepEqual(connected, []);
  reply = (res) => res.writeHead(302, { location: `http://127.0.0.1:${port}/elsewhere` }).end();
  assert.deepEqual((await run()).out.detail, 'HTTP 302');
  assert.deepEqual(received.map((r) => r.path), ['/files/plan.xlsx']);
});

test('a source without both ends of its period is not used', async () => {
  const { workbook: file } = sourceOf(PLAN);
  const { out } = await run({}, { source: sourceOf(PLAN, { workbook: { ...file, effective_to: null } }) });
  assert.deepEqual([out.result, out.code], ['unavailable', 'workbook_unreviewed']);
  assert.deepEqual(connected, []);
});

test('the shipped lookup is unavailable and gives the reason in its source record', async () => {
  const cwd = tempDir();
  const argv = Object.entries(ASKED).flatMap(([key, value]) => [`--${key}`, value]);
  const { code, stdout } = await promisify(execFile)(process.execPath, [join(scripts, 'lookup.mjs'), ...argv], { cwd }).catch((error) => error);
  const { permission } = reviewedSource();
  const out = JSON.parse(stdout);
  assert.deepEqual([code, out.result, out.code, out.reason], [1, 'unavailable', permission.code, permission.reason]);
  assert.deepEqual(JSON.parse(readFileSync(join(cwd, 'timetable.json'), 'utf8')), out);
  assert.ok(!existsSync(join(cwd, 'timetable.xlsx')));
});

test('the check passes each answer and finds a changed or missing one', async () => {
  for (const asked of [{}, { after: '11:00', before: '12:00' }, { date: '2027-03-08' }, { to: '강릉' }]) {
    const { cwd, source, out } = await run(asked);
    assert.deepEqual(check([], { cwd, source }), { code: 0, out: { result: 'passed', answer: out.result, trains: out.trains?.length ?? 0 } });
  }
  const { cwd, source, out } = await run();
  const file = join(cwd, 'timetable.json');
  writeFileSync(file, JSON.stringify({ ...out, trains: [{ ...out.trains[0], depart: '08:40' }] }));
  assert.equal(check([], { cwd, source }).out.result, 'failed');
  const { looked_up_at: at } = out;
  for (const looked_up_at of [undefined, 5, '2027-03-01', '2027-13-01T09:00:00.000Z', '2027-02-30T09:00:00.000Z', '2027-03-01T09:00Z', [at], { toString: 1, valueOf: 1 }]) {
    writeFileSync(file, JSON.stringify({ ...out, looked_up_at }));
    assert.equal(check([], { cwd, source }).out.result, 'invalid', JSON.stringify(looked_up_at));
  }
  const lists = Object.fromEntries(Object.entries(out.request).map(([key, value]) => [key, [value]]));
  for (const request of [null, { ...out.request, seats: 'available' }, lists]) {
    writeFileSync(file, JSON.stringify({ ...out, request }));
    assert.equal(check([], { cwd, source }).out.result, 'invalid', JSON.stringify(request));
  }
  writeFileSync(file, JSON.stringify(out));
  rmSync(join(cwd, 'timetable.xlsx'));
  assert.equal(check([], { cwd, source }).out.result, 'invalid');
  assert.equal(check([], { cwd: tempDir(), source }).out.result, 'invalid');
});

test('the check never passes a lookup that gave no answer', async () => {
  reply = () => {};
  const late = await run({}, { limitMs: 200 });
  assert.equal(check([], late).out.result, 'invalid');
  const broken = await run({}, { bytes: Buffer.from('broken') });
  assert.deepEqual(check([], broken), { code: 1, out: { result: 'failed', reasons: ['no answer: unreadable, not_a_workbook'] } });
  const closed = await run({}, { source: reviewedSource() });
  assert.deepEqual(check([], closed).out.reasons, ['no answer: unavailable, permission_unconfirmed']);
});
