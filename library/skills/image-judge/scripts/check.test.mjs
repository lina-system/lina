import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const node = (script, ...args) => spawnSync(process.execPath, [join(here, script), ...args], { encoding: 'utf8' });

// A finished run folder: two images, one released rental, three judges' votes and their tally.
function finishedRun(t) {
  const run = mkdtempSync(join(tmpdir(), 'check-test-'));
  t.after(() => rmSync(run, { recursive: true, force: true }));
  const at = name => join(run, name);
  writeFileSync(at('one.png'), 'first image bytes');
  writeFileSync(at('two.png'), 'second image bytes');
  writeFileSync(at('brief.md'), 'a red kite over a field\n');
  writeFileSync(at('config.json'), JSON.stringify({ judging: { judges: ['judge-a', 'judge-b', 'judge-c'], quorum: 2, threshold: 6 } }));
  writeFileSync(at('rental.json'), JSON.stringify({ leases: [{ lease: 'lease-1', state: 'released', end: 'done' }] }));
  assert.equal(node('check.mjs', 'files', run, at('one.png'), at('two.png')).status, 0);
  for (const [judge, image, score] of [['judge-a', 'one.png', 8], ['judge-b', 'one.png', 7], ['judge-c', 'one.png', 6], ['judge-a', 'two.png', 3], ['judge-b', 'two.png', 4]]) {
    assert.equal(node('vote.mjs', 'record', '--votes', at('votes.jsonl'), '--brief', at('brief.md'), '--judge', judge, '--image', image, '--score', String(score)).status, 0);
  }
  assert.equal(node('vote.mjs', 'tally', '--votes', at('votes.jsonl'), '--config', at('config.json'), '--files', at('files.json'), '--out', at('vote.json')).status, 0);
  const verify = () => {
    const out = node('check.mjs', 'verify', run);
    return { status: out.status, ...JSON.parse(out.stdout) };
  };
  const edit = (name, change) => writeFileSync(at(name), JSON.stringify(change(JSON.parse(readFileSync(at(name), 'utf8')))));
  return { run, at, verify, edit };
}

test('a finished run proves its files and rentals and reports the vote as judged without letting it set the result', t => {
  const r = finishedRun(t);
  const out = r.verify();
  assert.equal(out.status, 0);
  assert.deepEqual(out.problems, []);
  assert.deepEqual(out.proven, { files: 2, rentals: 1 });
  assert.deepEqual(out.judged, { passed: ['one.png'], failed: ['two.png'] });
});

test('an image changed, cut short or removed after it was recorded fails the check by name', t => {
  const r = finishedRun(t);
  writeFileSync(r.at('one.png'), 'first image BYTES');
  writeFileSync(r.at('two.png'), 'short');
  let out = r.verify();
  assert.equal(out.status, 1);
  assert.deepEqual(out.problems, ['one.png does not match its sha256', 'two.png is 5 bytes, not 18']);
  unlinkSync(r.at('one.png'));
  assert.deepEqual(r.verify().problems.slice(0, 1), ['one.png is missing']);
});

test('a recorded path that leaves the run folder fails the check', t => {
  const r = finishedRun(t);
  const outsideFile = join(mkdtempSync(join(tmpdir(), 'check-outside-')), 'secret.txt');
  writeFileSync(outsideFile, 'not part of the run');
  t.after(() => rmSync(dirname(outsideFile), { recursive: true, force: true }));
  symlinkSync(outsideFile, r.at('link.png'));
  r.edit('files.json', f => ({ files: [...f.files, { path: 'link.png', bytes: 19, sha256: 'x' }, { path: '../escape.png', bytes: 1, sha256: 'x' }] }));
  const out = r.verify();
  assert.equal(out.status, 1);
  assert.ok(out.problems.includes('link.png leads outside the run folder'));
  assert.ok(out.problems.includes('../escape.png is not inside the run folder'));
});

test('a rental still active, or requested with no lease id, fails the check', t => {
  const r = finishedRun(t);
  r.edit('rental.json', () => ({ leases: [
    { lease: 'lease-1', state: 'released' },
    { lease: 'lease-2', state: 'active' },
    { lease: null, state: 'requested', requested_at: '2026-01-01T00:00:00.000Z' },
  ] }));
  const out = r.verify();
  assert.equal(out.status, 1);
  assert.deepEqual(out.problems, ['rental lease-2 is not released', 'a rental requested at 2026-01-01T00:00:00.000Z has no lease id and may still be billing']);
  assert.equal(out.proven.rentals, 1);
});

test('a vote record edited after the tally, or a tally without its votes, fails the check', t => {
  const r = finishedRun(t);
  r.edit('vote.json', v => ({ ...v, images: v.images.map(i => ({ ...i, passed: true })) }));
  assert.deepEqual(r.verify().problems, ['vote.json does not match a recount of votes.jsonl']);
  unlinkSync(r.at('votes.jsonl'));
  assert.deepEqual(r.verify().problems, ['votes.jsonl is missing']);
});

test('a run with no rental record or no vote fails the check', t => {
  const r = finishedRun(t);
  unlinkSync(r.at('rental.json'));
  unlinkSync(r.at('vote.json'));
  const out = r.verify();
  assert.deepEqual(out.problems, ['rental.json is missing', 'vote.json is missing']);
  assert.equal(out.judged, null);
});

test('a vote.json that is not a tally fails the check, with or without votes.jsonl', t => {
  const r = finishedRun(t);
  const vote = readFileSync(r.at('vote.json'), 'utf8');
  const votes = readFileSync(r.at('votes.jsonl'), 'utf8');
  const notTallies = [null, false, 0, '', [], {}, { judges: ['judge-a'], quorum: 2, threshold: 6 }, { judges: ['judge-a', 'judge-b'], quorum: 'two', threshold: 6 }];
  for (const bad of notTallies) {
    for (const withVotes of [true, false]) {
      writeFileSync(r.at('vote.json'), JSON.stringify(bad));
      if (withVotes) writeFileSync(r.at('votes.jsonl'), votes);
      else unlinkSync(r.at('votes.jsonl'));
      const out = r.verify();
      const label = `${JSON.stringify(bad)} ${withVotes ? 'with' : 'without'} votes.jsonl`;
      assert.equal(out.status, 1, label);
      assert.ok(out.problems.some(p => p.startsWith('vote.json is not a tally')), `${label}: ${out.problems}`);
      assert.equal(out.judged, null, label);
    }
  }
  writeFileSync(r.at('vote.json'), vote);
  writeFileSync(r.at('votes.jsonl'), votes);
  assert.equal(r.verify().status, 0);
});

test('a files.json or rental.json in the wrong shape fails the check instead of reading as empty', t => {
  const r = finishedRun(t);
  const wrong = [
    ['files.json', null], ['files.json', []], ['files.json', { files: null }], ['files.json', { files: [null] }],
    ['files.json', { files: [{ path: 'one.png', bytes: '17', sha256: 'x' }] }],
    ['rental.json', null], ['rental.json', 'released'], ['rental.json', { leases: null }], ['rental.json', { leases: {} }], ['rental.json', { leases: [null] }],
  ];
  for (const [name, bad] of wrong) {
    const original = readFileSync(r.at(name), 'utf8');
    writeFileSync(r.at(name), JSON.stringify(bad));
    const out = r.verify();
    assert.equal(out.status, 1, `${name} ${JSON.stringify(bad)}`);
    assert.ok(out.problems.some(p => p.startsWith(`${name} is not a list`)), `${name} ${JSON.stringify(bad)}: ${out.problems}`);
    writeFileSync(r.at(name), original);
  }
  assert.equal(r.verify().status, 0);
});
