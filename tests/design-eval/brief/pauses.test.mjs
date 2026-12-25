import assert from 'node:assert/strict';
import { test } from 'node:test';
import { GAPS, PHRASES, judge, limitAll, limitOthers, listen, render, sameSaving, scaleOthers } from './pauses.mjs';

const before = render(PHRASES, GAPS);
const judged = (gaps, phrases = PHRASES) => judge(before, render(phrases, gaps));

test('the talking and the gaps are read back out of the sound', () => {
  assert.deepEqual(listen(before), { phrases: PHRASES, gaps: GAPS });
});

test('for the same time saved, the limit loses the rhythm and the equal share keeps it', () => {
  const limited = judged(limitOthers(GAPS));
  const scaled = judged(scaleOthers(GAPS, sameSaving(GAPS)));
  assert.equal(scaled.saved, limited.saved);
  assert.deepEqual(limited.broken, ['R2']);
  assert.deepEqual(scaled.broken, []);
});

test('each broken condition is reported on its own', () => {
  assert.deepEqual(judged(limitAll(GAPS)).broken, ['R2', 'E1']);
  assert.deepEqual(judged(GAPS).broken, ['R1']);
  assert.deepEqual(judged(scaleOthers(GAPS, 0.7), PHRASES.with(1, 'It sank.')).broken, ['R3']);
});
