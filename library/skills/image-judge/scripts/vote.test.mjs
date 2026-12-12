import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readJudging, readVotes, tally } from './vote.mjs';

const VOTE = join(dirname(fileURLToPath(import.meta.url)), 'vote.mjs');
const judging = { judges: ['judge-a', 'judge-b', 'judge-c'], quorum: 2, threshold: 6 };
const vote = (judge, image, score) => ({ judge, image, brief_sha256: 'b1', score, reason: '' });

test('each image gets the mean of the scores given and passes only with the quorum and the threshold', () => {
  const out = tally([vote('judge-a', 'one.png', 8), vote('judge-b', 'one.png', 5), vote('judge-a', 'two.png', 4), vote('judge-b', 'two.png', 6)], judging, ['one.png', 'two.png']);
  assert.equal(out.evidence, 'judged');
  assert.deepEqual(out.images.map(i => [i.image, i.mean, i.passed, i.missing]), [
    ['one.png', 6.5, true, ['judge-c']],
    ['two.png', 5, false, ['judge-c']],
  ]);
  assert.deepEqual(out.images[0].scores, { 'judge-a': 8, 'judge-b': 5 });
});

test('a judge that gave no answer is missing, not a zero, and can leave an image short of the quorum', () => {
  const out = tally([vote('judge-a', 'one.png', 9), vote('judge-b', 'one.png', null)], judging, ['one.png']);
  assert.deepEqual([out.images[0].mean, out.images[0].missing, out.images[0].passed], [9, ['judge-b', 'judge-c'], false]);
});

test('an image no judge voted on is listed and does not pass', () => {
  const out = tally([], judging, ['one.png']);
  assert.deepEqual(out.images, [{ image: 'one.png', scores: {}, missing: judging.judges, mean: null, passed: false }]);
});

test('votes that cannot count refuse the whole tally and are each named', () => {
  const bad = [
    vote('judge-a', 'one.png', 7), vote('judge-a', 'one.png', 9),
    vote('stranger', 'one.png', 7), vote('judge-b', 'other.png', 7),
    { ...vote('judge-c', 'one.png', 7), brief_sha256: 'b2' },
  ];
  assert.throws(() => tally(bad, judging, ['one.png']), error => {
    for (const part of ['judge-a voted twice on one.png', 'stranger, who is not a judge', 'other.png, which is not an image', '2 different briefs']) assert.match(error.message, new RegExp(part));
    return true;
  });
});

test('judging settings are refused when the quorum cannot be met or a judge is named twice', () => {
  assert.throws(() => readJudging(JSON.stringify({ ...judging, quorum: 4 })), /quorum/);
  assert.throws(() => readJudging(JSON.stringify({ ...judging, judges: ['judge-a', 'judge-a'] })), /distinct/);
  assert.deepEqual(readJudging(JSON.stringify(judging)), judging);
});

test('record appends one vote per call with the hash of the brief it was judged against', t => {
  const dir = mkdtempSync(join(tmpdir(), 'vote-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const brief = join(dir, 'brief.md');
  const votes = join(dir, 'votes.jsonl');
  writeFileSync(brief, 'a red kite over a field\n');
  const record = (...args) => spawnSync(process.execPath, [VOTE, 'record', '--votes', votes, '--brief', brief, '--image', 'one.png', ...args], { encoding: 'utf8' });
  assert.equal(record('--judge', 'judge-a', '--score', '7', '--reason', 'matches').status, 0);
  assert.equal(record('--judge', 'judge-b', '--no-answer').status, 0);
  assert.equal(record('--judge', 'judge-c', '--score', 'high').status, 1);
  assert.equal(record('--judge', 'judge-c').status, 1);
  const recorded = readVotes(readFileSync(votes, 'utf8'));
  const hash = createHash('sha256').update('a red kite over a field\n').digest('hex');
  assert.deepEqual(recorded.map(v => [v.judge, v.score, v.brief_sha256]), [['judge-a', 7, hash], ['judge-b', null, hash]]);
});
