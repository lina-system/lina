import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { checkBrief, compareBriefs, load } from './check.mjs';
import { answerKey, compareReadings, packets } from './readings.mjs';

const read = (name) => load(new URL(`cases/${name}.json`, import.meta.url));
const found = (problems) => problems.map(({ code, at }) => `${code} ${at}`);

// How many questions each request deserves, and the work it may start.
const CASES = {
  pauses: [0, 'trial'],
  complete: [0, 'production'],
  ambiguity: [1, 'production'],
  'open-choice': [0, 'production'],
  explore: [0, 'none'],
};
for (const [name, [questions, opens]] of Object.entries(CASES)) {
  test(`${name}: the brief passes, asks ${questions} and opens ${opens}`, () => {
    const { brief, input } = read(name);
    assert.deepEqual(checkBrief(brief, input), []);
    assert.deepEqual([brief.questions.length, brief.opens], [questions, opens]);
  });
}

const BAD = [
  ['pauses', 'suggestion-as-decision R9', 'a maybe became a requirement', (b) => b.required.push({ id: 'R9', text: 'Gaps stop at half a second.', from: { id: 'W2', quote: 'anything over half a second goes down to half a second' } })],
  ['ambiguity', 'suggestion-as-decision R1', 'a technique became a requirement', (b) => { b.required[0].from = { id: 'T1', quote: 'Rank by years' }; }],
  ['pauses', 'reference-as-decision R9', 'a reference became a requirement', (b) => b.required.push({ id: 'R9', text: 'Gaps are as short as on Harbour Hour.', from: { id: 'F1', quote: 'keeps moving' } })],
  ['pauses', 'unknown-as-decision R9', 'an unread source became a requirement', (b) => b.required.push({ id: 'R9', text: 'Gaps match last week.', from: { id: 'M2', quote: 'by hand' } })],
  ['pauses', 'no-source E1', 'an exception lost its source', (b) => { delete b.exceptions[0].from; }],
  ['pauses', 'misquoted E1', 'an exception quotes words nobody said', (b) => { b.exceptions[0].from.quote = 'leave that one roughly as it is'; }],
  ['pauses', 'words-changed said', 'the original words were tidied up', (b) => { b.said[0].text = b.said[0].text.replace('Okay so every', 'Every'); }],
  ['pauses', 'in-two-places T1', 'a technique also stands under open choices', (b) => b.open.push({ id: 'T1', text: 'The limit.', settle: 'Later.' })],
  ['open-choice', 'reference-lost F1', 'a reference was dropped', (b) => { b.references = []; }],
  ['pauses', 'unavailable-not-marked M2', 'an unread source is not marked', (b) => { b.unknown = []; }],
  ['complete', 'not-looked-first failure', 'no common failure was checked', (b) => { b.checked = b.checked.filter(({ kind }) => kind !== 'failure'); }],
  ['pauses', 'term-not-explained proportional scaling', 'an analogy hides where it breaks', (b) => { delete b.terms[0].breaks; }],
  ['explore', 'opens-too-much opens', 'an exploration opens production', (b) => { b.opens = 'production'; }],
  ['explore', 'opens-too-much opens', 'an exploration opens a trial', (b) => { b.opens = 'trial'; }],
  ['pauses', 'opens-too-much opens', 'a trial opens production', (b) => { b.opens = 'production'; }],
  ['ambiguity', 'question-changes-nothing Q1', 'both answers lead to one outcome', (b) => { b.questions[0].answers[1].changes = b.questions[0].answers[0].changes; }],
  ['ambiguity', 'question-not-checked Q1', 'the question skipped the evidence', (b) => { delete b.questions[0].checked; }],
  ['ambiguity', 'question-on-open-choice Q1', 'the question asks about a free choice', (b) => { b.questions[0].about = 'O1'; }],
  ['ambiguity', 'recommendation-rule Q1', 'an ordinary question has no recommendation', (b) => { delete b.questions[0].recommend; }],
  ['ambiguity', 'recommendation-rule Q1', 'a judgement carries a recommendation', (b) => { b.questions[0].kind = 'judgement'; }],
  ['complete', 'missing-part success', 'success is not described', (b) => { b.success = ''; }],
];
for (const [name, expected, why, spoil] of BAD) {
  test(`${name} refused, ${expected}: ${why}`, () => {
    const { brief, input } = read(name);
    spoil(brief);
    assert.deepEqual(found(checkBrief(brief, input)), [expected]);
  });
}

function corrected() {
  const { brief: original, input } = read('pauses');
  const correction = read('pauses-correction');
  const next = structuredClone(original);
  next.said.push(correction.said);
  next.exceptions[0] = {
    id: 'E1',
    text: 'The gap before Teo answers about his brother may shrink, but lasts at least two seconds.',
    from: { id: 'W3', quote: 'never under two seconds' },
  };
  return { original, next, correction, input: { ...input, said: next.said } };
}

test('the next brief passes when only the corrected exception changed', () => {
  const { original, next, correction, input } = corrected();
  assert.deepEqual(checkBrief(next, input), []);
  assert.deepEqual(compareBriefs(original, next, correction), []);
});

const LATER = [
  ['lost R2', 'a requirement disappeared', (b) => b.required.splice(1, 1)],
  ['altered R2', 'a requirement was softened', (b) => { b.required[1].text = 'Gaps mostly keep their order.'; }],
  ['moved T1', 'a technique became a requirement', (b) => b.required.push(b.techniques.shift())],
  ['added R9', 'a requirement came from nowhere', (b) => b.required.push({ ...b.required[0], id: 'R9' })],
  ['altered wants', 'a trial became a finished result', (b) => { b.wants = 'finished'; }],
  ['correction-not-applied E1', 'the old exception is still there', (b, original) => { b.exceptions = original.exceptions; }],
  ['words-changed said', 'the correction itself was not kept', (b) => b.said.pop()],
];
for (const [expected, why, spoil] of LATER) {
  test(`next brief refused, ${expected}: ${why}`, () => {
    const { original, next, correction } = corrected();
    spoil(next, original);
    assert.deepEqual(found(compareBriefs(original, next, correction)), [expected]);
  });
}

test('the answers reject broken exceptions and accept every layout and method that keeps the brief', () => {
  assert.deepEqual(answerKey().examples, {
    X1: { verdict: 'accept', breaks: [] },
    X2: { verdict: 'reject', breaks: ['GI'] },
    X3: { verdict: 'accept', breaks: [] },
    X4: { verdict: 'reject', breaks: ['ZU'] },
    X5: { verdict: 'accept', breaks: [] },
  });
});

const READINGS = [
  ['readings that agree with the brief pass', [], () => {}],
  ['one reader accepts the broken exception', ['readers-differ example X4', 'not-the-brief example X4'], (a) => { a.examples.X4 = { verdict: 'accept', breaks: [] }; }],
  ['one reader rejects another layout', ['readers-differ example X5', 'not-the-brief example X5'], (a) => { a.examples.X5 = { verdict: 'reject', breaks: ['MO'] }; }],
  ['a rejection for the wrong reason', ['readers-differ example X4', 'not-the-brief example X4'], (a) => { a.examples.X4.breaks = ['KA']; }],
  ['both readers take a suggestion for a requirement', ['not-the-brief statement PL', 'not-the-brief statement PL'], (a, b) => { a.statements.PL = b.statements.PL = 'required'; }],
  ['one reader leaves a line out', ['readers-differ statement SO', 'not-answered statement SO'], (a) => { delete a.statements.SO; }],
];
for (const [name, expected, change] of READINGS) {
  test(`readings: ${name}`, () => {
    const [a, b] = [answerKey(), answerKey()];
    change(a, b);
    assert.deepEqual(found(compareReadings(a, b)), expected);
  });
}

test('the committed packets are the ones this brief makes', () => {
  for (const [path, text] of Object.entries(packets())) assert.equal(readFileSync(new URL(path, import.meta.url), 'utf8'), text, path);
});
