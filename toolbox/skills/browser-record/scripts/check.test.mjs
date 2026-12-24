import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { main } from './check.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const script = join(here, 'check.mjs');
const page = readFileSync(join(here, '../SKILL.md'), 'utf8');
const example = JSON.parse(page.split('```json\n')[1].split('```')[0]);
const temps = [];
after(() => temps.forEach((dir) => rmSync(dir, { recursive: true, force: true })));

function folder(content) {
  const dir = mkdtempSync(join(tmpdir(), 'browser-record-'));
  temps.push(dir);
  if (content !== undefined) writeFileSync(join(dir, 'record.json'), content);
  return dir;
}

// The example record after `edit`, checked.
async function checked(edit = () => {}) {
  const record = structuredClone(example);
  edit(record);
  return main([], { cwd: folder(JSON.stringify(record)) });
}

test('the record the skill page shows passes, and gives the same output from the command line', async () => {
  const { code, out } = await checked();
  assert.deepEqual([code, out.result, out.reads, out.reasons], [0, 'passed', 4, []]);
  assert.deepEqual(out.choices, [{ want: 'a mug in stock', outcome: 'chosen' }]);
  assert.deepEqual(out.changes, [{ what: 'order one Blue', settled: true }]);
  const printed = execFileSync(process.execPath, [script], { cwd: folder(JSON.stringify(example)), encoding: 'utf8' });
  assert.deepEqual(JSON.parse(printed), out);
});

test('a time may carry the fractions that Python and date print', async () => {
  for (const fraction of ['.1', '.123', '.123456', '.123456789']) {
    const { code, out } = await checked((record) => { record.reads[0].at = `2026-12-15T10:00:00${fraction}+09:00`; });
    assert.deepEqual([code, out.result], [0, 'passed'], fraction);
  }
});

test('a choice holds only on a complete list, and only for an item whose details fit', async () => {
  const cases = [
    [(c) => { c.total = 5; }, 'unresolved', 'Blue was taken from a list that is not complete, 2 of 5 items seen'],
    [(c) => { c.total = null; }, 'unresolved', 'Blue was taken from a list that is not complete, 2 of an unknown number of items seen'],
    [(c) => { c.total = 5; c.chosen = null; }, 'unresolved', 'unresolved, 2 of 5 items seen'],
    [(c) => { c.total = 5; c.chosen = null; c.fallback = 'a cup'; }, 'unresolved', 'a cup was taken from a list that is not complete, 2 of 5 items seen'],
    [(c) => { c.chosen = 'Gray'; }, 'chosen', 'Gray was chosen, and its own details do not fit'],
    [(c) => { c.chosen = null; }, 'none', 'Blue fits, and nothing was chosen'],
    [(c) => { c.chosen = null; c.fallback = 'a cup'; }, 'fallback', 'Blue fits, and the fallback a cup was taken'],
    [(c) => { c.chosen = null; c.fallback = 'a cup'; c.items[0].fits = false; }, 'fallback', null],
    [(c) => { c.chosen = null; c.fallback = 'a cup'; c.items = []; c.total = 0; }, 'fallback', null],
    [(c) => { c.chosen = null; c.items = []; c.total = 0; }, 'none', null],
  ];
  for (const [edit, outcome, why] of cases) {
    const { code, out } = await checked((record) => edit(record.choices[0]));
    assert.equal(out.choices[0].outcome, outcome, String(edit));
    assert.deepEqual([code, out.reasons], why ? [1, [`a mug in stock: ${why}`]] : [0, []], String(edit));
  }
});

test('a change holds only when it was sent once and its receipt was read afterwards', async () => {
  const cases = [
    [(c) => { c.sent = 2; }, 'sent 2 times'],
    [(c) => { c.receipt = null; }, 'no receipt was found, so its outcome is unknown'],
    [(c) => { c.receipt = 'gray'; }, 'the receipt gray was read before it was sent'],
    // The same clock time in another zone is another instant.
    [(c) => { c.at = '2026-12-15T10:01:30-09:00'; }, 'the receipt order was read before it was sent'],
  ];
  for (const [edit, why] of cases) {
    const { code, out } = await checked((record) => edit(record.changes[0]));
    assert.deepEqual([code, out.result, out.reasons], [1, 'failed', [`order one Blue: ${why}`]]);
    assert.equal(out.changes[0].settled, false);
  }
});

test('a record that is not as the page says is invalid, and each problem is named', async () => {
  const cases = [
    [(r) => { delete r.changes; }, 'record.json needs "changes"'],
    [(r) => { r.profile = 'work'; }, 'record.json: unknown key "profile"'],
    [(r) => { r.reads = []; r.choices = []; r.changes = []; }, 'reads has no entry'],
    [(r) => { r.reads[1].id = 'list'; r.choices = []; }, 'reads[1]: list is used twice'],
    [(r) => { r.reads[0].page = 'file:///etc/hosts'; }, 'reads[0]: page is not an http or https address with no sign-in, or app:<name>'],
    [(r) => { r.reads[0].page = 'https://user:pw@shop.example/'; }, 'reads[0]: page is not an http or https address with no sign-in, or app:<name>'],
    [(r) => { r.reads[0].at = '2026-02-30T10:00:00Z'; }, 'reads[0]: at is not a time with an offset, such as 2026-12-15T10:04:30+09:00'],
    [(r) => { r.reads[0].at = '2026-12-15T10:00:00'; }, 'reads[0]: at is not a time with an offset, such as 2026-12-15T10:04:30+09:00'],
    [(r) => { r.choices[0].items[0].read = 'nowhere'; }, 'choices[0].items[0] names the read nowhere, which is not in reads'],
    [(r) => { r.choices[0].items[1].name = 'Blue'; }, 'choices[0].items[1]: Blue is listed twice'],
    [(r) => { r.choices[0].chosen = 'Red'; }, 'choices[0]: chosen is not one of its items'],
    [(r) => { r.choices[0].fallback = 'a cup'; }, 'choices[0] has both a chosen item and a fallback'],
    [(r) => { r.choices[0].total = 1; }, 'choices[0] lists more items than its total'],
    [(r) => { r.changes[0].sent = 0; }, 'changes[0]: sent is not a whole number above 0'],
    [(r) => { r.changes[0].receipt = 'nowhere'; }, 'changes[0] names the read nowhere, which is not in reads'],
  ];
  for (const [edit, problem] of cases) {
    assert.deepEqual(await checked(edit), { code: 2, out: { result: 'invalid', problems: [problem] } }, String(edit));
  }
  assert.equal((await checked((r) => { r.reads[0].page = 'app:Notes'; })).code, 0);
});

test('a missing, unreadable or linked record and an argument are invalid', async () => {
  const problems = async (dir, argv = []) => {
    const { code, out } = await main(argv, { cwd: dir });
    assert.equal(code, 2);
    return out.problems.join('; ');
  };
  assert.equal(await problems(folder()), 'record.json was not uploaded');
  assert.match(await problems(folder('{"reads": [')), /^record\.json is not UTF-8 JSON: /);
  assert.match(await problems(folder(Buffer.from([0xff, 0xfe]))), /^record\.json is not UTF-8 JSON: /);
  assert.equal(await problems(folder('[]')), 'record.json is not an object');
  const linked = folder();
  symlinkSync(join(folder(JSON.stringify(example)), 'record.json'), join(linked, 'record.json'));
  assert.equal(await problems(linked), 'record.json is not a file inside the result folder');
  assert.match(await problems(folder(JSON.stringify(example)), ['x']), /^usage: /);
});
