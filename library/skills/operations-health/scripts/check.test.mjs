import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { main } from './check.mjs';

const script = join(dirname(fileURLToPath(import.meta.url)), 'check.mjs');
const temps = [];
after(() => {
  for (const dir of temps) rmSync(dir, { recursive: true, force: true });
});

const EARLY = '2026-12-15T10:00:00+09:00';
const LATE = '2026-12-15T10:04:30+09:00';
const http = (healthy, more) => ({ service: 'web', check: 'http', healthy, ...more });
const disk = (healthy, more) => ({ service: 'db', check: 'disk', healthy, ...more });
const before = (checks = [http(true)], more) => ({ taken_at: EARLY, checks, ...more });
const later = (checks = [http(true)], more) => ({ taken_at: LATE, rolled_back: false, checks, ...more });

function tempDir() {
  const dir = mkdtempSync(join(tmpdir(), 'operations-health-'));
  temps.push(dir);
  return dir;
}

// A string or bytes are written as they are; anything else as JSON; undefined leaves the file out.
function folder(beforeFile, afterFile) {
  const dir = tempDir();
  for (const [name, data] of [['health-before.json', beforeFile], ['health-after.json', afterFile]]) {
    if (data !== undefined) writeFileSync(join(dir, name), typeof data === 'string' || Buffer.isBuffer(data) ? data : JSON.stringify(data));
  }
  return dir;
}

const run = (beforeFile, afterFile) => main([], { cwd: folder(beforeFile, afterFile) });

async function problemsOf(beforeFile, afterFile) {
  const { code, out } = await run(beforeFile, afterFile);
  assert.equal(code, 2);
  assert.equal(out.result, 'invalid');
  return out.problems;
}

test('healthy checks after a change that was not rolled back pass', async () => {
  const got = await run(
    before([http(true), disk(true)]),
    later([disk(true), http(true, { detail: 'HTTP 200 in 85 ms' })]),
  );
  assert.deepEqual(got, {
    code: 0,
    out: {
      result: 'passed',
      rolled_back: false,
      taken_at: { before: EARLY, after: LATE },
      checks: [
        { service: 'web', check: 'http', before: true, after: true, detail: 'HTTP 200 in 85 ms' },
        { service: 'db', check: 'disk', before: true, after: true },
      ],
      reasons: [],
    },
  });
});

test('a check that was unhealthy before and is healthy after passes', async () => {
  const { code, out } = await run(before([http(false, { detail: 'HTTP 502' })]), later());
  assert.equal(code, 0);
  assert.deepEqual(out.checks, [{ service: 'web', check: 'http', before: false, after: true }]);
});

test('unhealthy checks after the change fail, each with what it saw', async () => {
  const { code, out } = await run(
    before([http(true), disk(true)]),
    later([disk(false), http(false, { detail: 'HTTP 502' })]),
  );
  assert.equal(code, 1);
  assert.equal(out.result, 'failed');
  assert.deepEqual(out.reasons, [
    'web/http: not healthy after the change: HTTP 502',
    'db/disk: not healthy after the change',
  ]);
});

test('a rolled back change fails even when every check is healthy', async () => {
  const { code, out } = await run(before(), later([http(true)], { rolled_back: true }));
  assert.equal(code, 1);
  assert.equal(out.result, 'failed');
  assert.equal(out.rolled_back, true);
  assert.deepEqual(out.reasons, ['the change was rolled back, so it is not proven']);
});

test('a rollback and an unhealthy check are both reasons', async () => {
  const { code, out } = await run(before(), later([http(false)], { rolled_back: true }));
  assert.equal(code, 1);
  assert.deepEqual(out.reasons, [
    'the change was rolled back, so it is not proven',
    'web/http: not healthy after the change',
  ]);
});

test('both files must list the same service and check pairs', async () => {
  assert.deepEqual(await problemsOf(before([http(true)]), later([{ ...http(true), service: 'api' }])), [
    'web/http is in health-before.json and not in health-after.json',
    'api/http is in health-after.json and not in health-before.json',
  ]);
  assert.deepEqual(await problemsOf(before([http(true)]), later([{ ...http(true), check: 'tcp' }])), [
    'web/http is in health-before.json and not in health-after.json',
    'web/tcp is in health-after.json and not in health-before.json',
  ]);
});

test('the after time is compared with the before time as an instant', async () => {
  const at = async (first, second) => (await run(before(undefined, { taken_at: first }), later(undefined, { taken_at: second }))).code;
  const earlier = ['health-after.json: taken_at is earlier than the taken_at of health-before.json'];
  assert.equal(await at(LATE, LATE), 0);
  assert.equal(await at('2026-12-15T10:00:00+09:00', '2026-12-15T01:00:00Z'), 0);
  assert.equal(await at('2026-12-15T10:00:00+09:00', '2026-12-15T01:30:00Z'), 0);
  assert.equal(await at('2026-12-15T01:30:00Z', '2026-12-14T20:30:00-05:00'), 0);
  assert.equal(await at('2024-02-29T23:59:59Z', '2024-03-01T00:00:00Z'), 0);
  for (const [first, second] of [
    [LATE, EARLY],
    ['2026-12-15T01:30:00Z', '2026-12-15T10:00:00+09:00'],
    ['2026-12-15T10:00:00.000000002Z', '2026-12-15T10:00:00.000000001Z'],
    ['2026-12-15T10:00:00.1235Z', '2026-12-15T10:00:00.1234Z'],
    ['0100-01-01T00:00:00Z', '0099-12-31T23:59:59Z'],
  ]) {
    assert.deepEqual(await problemsOf(before(undefined, { taken_at: first }), later(undefined, { taken_at: second })), earlier, `${first} then ${second}`);
  }
});

test('a time that is not a real time with an offset is refused', async () => {
  for (const taken_at of [
    '2026-12-15T10:00:00',
    '2026-12-15',
    '2026-02-30T10:00:00Z',
    '2025-02-29T10:00:00Z',
    '2026-13-01T10:00:00Z',
    '0000-01-01T10:00:00Z',
    '2026-12-15T24:00:00Z',
    '2026-12-15T10:60:00Z',
    '2026-12-15T10:00:60Z',
    '2026-12-15T10:00:00+24:00',
    '2026-12-15T10:00:00+09:60',
    '2026-12-15T10:00:00.1234567890Z',
    '2026-12-15T10:00:00Z\n',
    1765760000,
    null,
  ]) {
    assert.deepEqual(
      await problemsOf(before(undefined, { taken_at }), later()),
      ['health-before.json: taken_at is not a time with an offset, such as 2026-12-15T10:04:30+09:00'],
      JSON.stringify(taken_at),
    );
  }
});

test('missing files and files that are not JSON are listed together', async () => {
  const problems = await problemsOf(undefined, '{"taken_at":');
  assert.equal(problems[0], 'health-before.json: was not uploaded');
  assert.match(problems[1], /^health-after\.json: is not JSON: \S/);
  assert.equal(problems.length, 2);
});

test('a detail that is not text and a file that is not UTF-8 are refused', async () => {
  assert.deepEqual(await problemsOf(before(), later([http(true, { detail: '\ud800' })])), [
    'health-after.json: checks[0]: detail is not a string of text',
  ]);
  const raw = Buffer.concat([Buffer.from('{"taken_at": "2026-12-15T10:00:00+09:00", "checks": [{"service": "web", "check": "http", "healthy": true, "detail": "'), Buffer.from([0xff]), Buffer.from('"}]}')]);
  assert.deepEqual(await problemsOf(raw, later()), ['health-before.json: is not UTF-8 text']);
});

test('a file that does not have the described shape is refused', async () => {
  const refused = async (beforeFile, afterFile, expected) =>
    assert.deepEqual(await problemsOf(beforeFile, afterFile), expected);
  await refused('[]', 'null', ['health-before.json: is not an object', 'health-after.json: is not an object']);
  await refused(before(undefined, { rolled_back: false }), later(undefined, { note: 'ok' }), [
    'health-before.json: unknown key "rolled_back"',
    'health-after.json: unknown key "note"',
  ]);
  await refused({}, {}, [
    'health-before.json: needs "taken_at"',
    'health-before.json: needs "checks"',
    'health-after.json: needs "taken_at"',
    'health-after.json: needs "checks"',
    'health-after.json: needs "rolled_back"',
  ]);
  await refused(before([]), later('web', { rolled_back: 'no' }), [
    'health-before.json: checks is not a list with at least one entry',
    'health-after.json: rolled_back is not true or false',
    'health-after.json: checks is not a list with at least one entry',
  ]);
});

test('an entry that does not have the described shape is refused', async () => {
  const entries = [
    'web',
    { ...http(true), service: '-web', extra: 1 },
    { ...http(true), check: 'a/b' },
    { ...http(true), service: 'a'.repeat(65) },
    http('yes', { detail: 200 }),
    {},
    disk(true),
    disk(true),
  ];
  assert.deepEqual(await problemsOf(before(entries), later()), [
    'health-before.json: checks[0]: is not an object',
    'health-before.json: checks[1]: unknown key "extra"',
    'health-before.json: checks[1]: service is not a name',
    'health-before.json: checks[2]: check is not a name',
    'health-before.json: checks[3]: service is not a name',
    'health-before.json: checks[4]: healthy is not true or false',
    'health-before.json: checks[4]: detail is not a string of text',
    'health-before.json: checks[5]: needs "service"',
    'health-before.json: checks[5]: needs "check"',
    'health-before.json: checks[5]: needs "healthy"',
    'health-before.json: checks[7]: db/disk is listed twice',
  ]);
});

test('a health file must be a file inside the result folder', async () => {
  const outside = join(folder(before()), 'health-before.json');
  const dir = folder(undefined, later());
  symlinkSync(outside, join(dir, 'health-before.json'));
  const refused = { code: 2, out: { result: 'invalid', problems: ['health-before.json: is not a file inside the result folder'] } };
  assert.deepEqual(await main([], { cwd: dir }), refused);

  rmSync(join(dir, 'health-before.json'));
  mkdirSync(join(dir, 'health-before.json'));
  assert.deepEqual(await main([], { cwd: dir }), refused);
});

test('an argument is refused', async () => {
  const got = await main(['--fix'], { cwd: folder(before(), later()) });
  assert.deepEqual(got, {
    code: 2,
    out: { result: 'invalid', problems: ['usage: node check.mjs, run from the result folder that holds health-before.json and health-after.json'] },
  });
});

const cli = (cwd) =>
  new Promise((done) => {
    execFile(process.execPath, [script], { cwd }, (err, stdout) => done({ code: err ? err.code : 0, stdout }));
  });

test('the command exits and prints as main answers', async () => {
  for (const [dir, code, result] of [
    [folder(before(), later()), 0, 'passed'],
    [folder(before(), later([http(false)])), 1, 'failed'],
    [folder(before(), undefined), 2, 'invalid'],
  ]) {
    const got = await cli(dir);
    const out = JSON.parse(got.stdout);
    assert.equal(got.code, code);
    assert.equal(out.result, result);
    assert.deepEqual({ code, out }, await main([], { cwd: dir }));
  }
});

test('the same files give the same bytes from any folder', async () => {
  for (const files of [
    [before(), later([http(false, { detail: 'timeout' })])],
    [undefined, '{'],
  ]) {
    const [first, second] = [await cli(folder(...files)), await cli(folder(...files))];
    assert.deepEqual(first, second);
  }
});
