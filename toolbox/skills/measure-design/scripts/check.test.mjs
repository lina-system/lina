import assert from 'node:assert/strict';
import { test } from 'node:test';
import { InputError, unlisted, unmeasured, validate } from './check.mjs';

const value = (name, kind, text) => ({ name, kind, value: text, use: 'body text' });
const row = (text) => ({ value: text, amount: 1, views: ['390-light'], example: 'p.note' });
const design = { source: 'https://page.test/', values: [value('text/main', 'color', '#1A1A1A'), value('text/size', 'size', '16px')] };

test('a listed value that nobody measured fails by its name', () => {
  assert.deepEqual(unmeasured(design, { kinds: { color: [row('#1a1a1a')], size: [row('16px')] } }), []);
  assert.deepEqual(unmeasured(design, { kinds: { color: [row('#1a1a1b')], size: [row('16px')] } }), ['text/main: no color #1A1A1A was measured']);
});

test('a value of the right number under another kind is not a match', () => {
  assert.deepEqual(unmeasured(design, { kinds: { surface: [row('#1a1a1a')], size: [row('16px')] } }), ['text/main: no color #1A1A1A was measured']);
});

test('a built page fails on each value outside the list, only for kinds the list covers', () => {
  const kinds = { color: [row('#1a1a1a'), row('#ff0000')], size: [row('16px')], radius: [row('9px')] };
  assert.deepEqual(unlisted(design, { kinds }), ['color #ff0000 is not in the list (p.note, 390-light)']);
});

test('a built page fails on faint text, with the lower bar for large text', () => {
  const pair = (contrast, large) => ({ ...row('#1a1a1a'), on: '#777777', contrast, large });
  const problems = unlisted(design, { kinds: { pair: [pair(3.5, false), pair(3.5, true), pair(null, false)] } });
  assert.deepEqual(problems, ['text #1a1a1a on #777777 has contrast 3.5, below 4.5 (p.note, 390-light)']);
});

test('a list that cannot be checked is refused', () => {
  const kinds = {};
  for (const values of [[], [{ ...design.values[0], kind: 'mood' }], [design.values[0], design.values[0]]])
    assert.throws(() => validate({ values }, { kinds }), InputError);
  assert.throws(() => validate(design, {}), InputError);
});
