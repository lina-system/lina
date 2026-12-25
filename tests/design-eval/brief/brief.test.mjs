import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { changesToJudge, checkBrief, checkNext, compareBriefs, load } from './check.mjs';
import { answerKey, checkReadings, packets } from './readings.mjs';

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

// An empty list of exceptions is allowed: a request may have none.
test('a brief may have no exception', () => {
  const { brief, input } = read('complete');
  brief.exceptions = [];
  assert.deepEqual(checkBrief(brief, input), []);
});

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
  ['complete', 'missing-part success', 'success is not described', (b) => { b.success = ' '; }],
  ['pauses', 'missing-part required', 'no requirement is left', (b) => { b.required = []; }],
  ['complete', 'missing-part action.what', 'it does not say what recurs', (b) => { delete b.action.what; }],
  ['complete', 'missing-part action.who', 'it does not say who needs it', (b) => { b.action.who = ''; }],
  ['complete', 'missing-part action.when', 'it does not say when it recurs', (b) => { b.action.when = ' '; }],
  ['pauses', 'no-text E1', 'an exception says nothing', (b) => { b.exceptions[0].text = ' '; }],
  ['pauses', 'no-text F1', 'a reference names nothing', (b) => { b.references[0].what = ''; }],
  ['pauses', 'attempt-changed attempt', 'the earlier failure was softened', (b) => { b.attempt.failed = 'It was not quite right.'; }],
  ['open-choice', 'misquoted O1', 'an open choice quotes words nobody said', (b) => { b.open[0].from.quote = 'I leave the rest to you'; }],
  ['complete', 'not-looked-first earlier', 'the earlier approach is listed with nothing found', (b) => { b.checked[2].found = ''; }],
  ['explore', 'unknown-want wants', 'what is wanted is not one of the three', (b) => { b.wants = 'a look around'; }],
  ['explore', 'unknown-want wants', 'what is wanted is a name every object has', (b) => { b.wants = 'constructor'; }],
  ['ambiguity', 'question-changes-nothing Q1', 'the question has a single answer', (b) => { b.questions[0].answers.pop(); }],
  ['ambiguity', 'question-changes-nothing Q1', 'two of three answers lead to one outcome', (b) => b.questions[0].answers.push({ ...b.questions[0].answers[0], answer: 'Neither' })],
  ['complete', 'named-like-a-field success', 'an item has the name of a field, so a correction could mean either', (b) => { b.unknown.push({ id: 'success', what: 'The date.' }); }],
  ['complete', 'missing-part title', 'the title is blank', (b) => { b.title = ' '; }],
  ['complete', 'not-looked-first example', 'no example was looked at', (b) => { b.checked = b.checked.filter(({ kind }) => kind !== 'example'); }],
  ['complete', 'not-looked-first failure', 'it does not say what was looked at', (b) => { b.checked.find(({ kind }) => kind === 'failure').what = ''; }],
  ['pauses', 'term-not-explained proportional scaling', 'a term has no plain meaning', (b) => { delete b.terms[0].means; }],
  ['pauses', 'term-not-explained proportional scaling', 'a term has no example', (b) => { b.terms[0].example = ' '; }],
  ...['said', 'required', 'exceptions', 'references', 'techniques', 'open', 'unknown', 'checked', 'terms', 'questions']
    .map((list) => ['complete', `missing-part ${list}`, 'the list is gone', (b) => { delete b[list]; }]),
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
  // The old sentence says that this gap must stay full size, which the correction made false.
  next.terms[0].breaks = 'It is like making a photo smaller. Here one gap stops at two seconds, and a photo cannot do that.';
  return { original, next, correction, input };
}

test('the next brief passes with the corrected exception, and the corrected item and changed term are shown to a person', () => {
  const { original, next, correction, input } = corrected();
  assert.deepEqual(checkNext({ brief: original, input }, correction, JSON.stringify(next)), {
    problems: [],
    toJudge: [
      ...['text', 'from'].map((key) => ({ at: `E1, ${key}`, was: original.exceptions[0][key], is: next.exceptions[0][key] })),
      { at: 'proportional scaling, breaks', was: original.terms[0].breaks, is: next.terms[0].breaks },
    ],
  });
  assert.deepEqual(changesToJudge(original, original, correction), []);
  next.terms[0].source = 'a colleague';
  assert.deepEqual(changesToJudge(original, next, correction).at(-1), { at: 'proportional scaling, source', was: undefined, is: 'a colleague' });
});

test('everything that a correction names is shown to a person, also a field, a new item and one that is gone', () => {
  const { original, next, correction, input } = corrected();
  correction.changes.push('success', 'E2');
  next.success = 'Anything goes.';
  next.exceptions.push({ ...next.exceptions[0], id: 'E2', text: 'Every gap may vanish.' });
  const { problems, toJudge } = checkNext({ brief: original, input }, correction, JSON.stringify(next));
  assert.deepEqual(problems, []);
  assert.deepEqual(toJudge.filter(({ at }) => ['success', 'E2'].includes(at)), [
    { at: 'success', was: original.success, is: 'Anything goes.' },
    { at: 'E2', was: undefined, is: next.exceptions[1] },
  ]);
  next.exceptions = [];
  assert.deepEqual(found(checkNext({ brief: original, input }, correction, JSON.stringify(next)).problems), ['lost E1']);
});

test('the next brief is refused when a list is gone or a key is written twice', () => {
  const { original, next, correction, input } = corrected();
  const check = (text) => found(checkNext({ brief: original, input }, correction, text).problems);
  assert.deepEqual(check(JSON.stringify({ ...next, open: undefined })), ['missing-part open']);
  assert.deepEqual(check(JSON.stringify(next).replace('"opens":', '"opens":"production","opens":')), ['repeated-key opens']);
});

const LATER = [
  ['lost R2', 'a requirement disappeared', (b) => b.required.splice(1, 1)],
  ['altered R2', 'a requirement was softened', (b) => { b.required[1].text = 'Gaps mostly keep their order.'; }],
  ['moved T1', 'a technique became a requirement', (b) => b.required.push(b.techniques.shift())],
  ['added R9', 'a requirement came from nowhere', (b) => b.required.push({ ...b.required[0], id: 'R9' })],
  ['altered wants', 'a trial became a finished result', (b) => { b.wants = 'finished'; }],
  ['altered opens', 'the trial may no longer start', (b) => { b.opens = 'none'; }],
  ['altered title', 'the title says something else', (b) => { b.title = 'Every gap becomes half a second'; }],
  ['altered action', 'somebody else needs it', (b) => { b.action.who = 'Listeners'; }],
  ['altered success', 'success became smaller', (b) => { b.success = 'The interview is shorter.'; }],
  ['altered attempt', 'the earlier failure was softened', (b) => { b.attempt.failed = 'It was not quite right.'; }],
  ['altered checked', 'what was found was rewritten', (b) => { b.checked[1].found = 'Nothing.'; }],
  ['altered limit', 'the experiment says the opposite', (b) => { b.limit.found = 'The half-second limit works best.'; }],
  ['altered limit', 'the experiment disappeared', (b) => { delete b.limit; }],
  ['altered questions', 'a question came from nowhere', (b) => b.questions.push({ id: 'Q9', ask: 'Publish now?' })],
  ['altered terms', 'an explained word disappeared', (b) => b.terms.pop()],
  ['altered deadline', 'a new field came from nowhere', (b) => { b.deadline = 'Friday'; }],
  ['correction-not-applied E1', 'the old exception is still there', (b, original) => { b.exceptions = original.exceptions; }],
  ['correction-not-applied E1', 'the new exception cites the old words', (b) => { b.exceptions[0].from = { id: 'W1', quote: 'never under two seconds' }; }],
  ['correction-not-applied E1', 'the new exception quotes nothing', (b) => { b.exceptions[0].from.quote = ''; }],
  ['correction-not-applied E1', 'the new exception quotes words nobody said', (b) => { b.exceptions[0].from.quote = 'at least two seconds'; }],
  ['correction-not-applied E1', 'only the source changed, not the exception', (b, original) => { b.exceptions[0].text = original.exceptions[0].text; }],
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
  ['one reader gives no example answer', ['readers-differ example X1', 'not-answered example X1'], (a) => { a.examples.X1 = null; }],
  ['readers differ on what is wanted', ['readers-differ wants', 'not-the-brief wants'], (a) => { a.wants = 'finished'; }],
  ['readers differ on whether production may start', ['readers-differ production', 'not-the-brief production'], (a) => { a.production = 'yes'; }],
  ['one goal is blank and one is missing', ['not-answered goal', 'not-answered goal'], (a, b) => { a.goal = ' '; delete b.goal; }],
  ['a goal still holds the text of the empty form', ['not-answered goal'], (a) => { a.goal = 'one sentence in your own words'; }],
  ['a reader adds a field', ['not-in-form limit'], (a) => { a.limit = 'Every gap is at most half a second.'; }],
  ['a reader adds a statement', ['not-in-form statements.ZZ'], (a) => { a.statements.ZZ = 'required'; }],
  ['a reader adds an example', ['not-in-form examples.X9'], (a) => { a.examples.X9 = { verdict: 'accept', breaks: [] }; }],
  ['a reader adds a remark to an example', ['not-in-form examples.X1.unless'], (a) => { a.examples.X1.unless = 'it is too fast'; }],
];
for (const [name, expected, change] of READINGS) {
  test(`readings: ${name}`, () => {
    const [a, b] = [{ goal: 'Shorter gaps.', ...answerKey() }, { goal: 'Less waiting.', ...answerKey() }];
    change(a, b);
    assert.deepEqual(found(checkReadings(JSON.stringify(a), JSON.stringify(b))), expected);
  });
}

test('readings: one file given as both readers is refused', () => {
  const one = JSON.stringify({ goal: 'Shorter gaps.', ...answerKey() });
  assert.deepEqual(found(checkReadings(one, one)), ['same-file readings']);
  assert.deepEqual(found(checkReadings(one, JSON.stringify(JSON.parse(one), null, 2))), ['same-file readings']);
});

test('readings: a key answered twice is refused, even when the last answer is right', () => {
  const one = JSON.stringify({ goal: 'Shorter "KA": gaps.', ...answerKey() });
  const other = JSON.stringify({ goal: 'Less waiting.', ...answerKey() });
  assert.deepEqual(found(checkReadings(one.replace('"KA":', '"KA":"open","KA" :'), other)), ['repeated-key KA']);
});

test('readings: the command shows both goals and leaves their meaning to a person', () => {
  const folder = mkdtempSync(join(tmpdir(), 'brief-readings-'));
  try {
    const files = ['Make every gap longer.', 'Cut the talking.\nreadings: ok'].map((goal, at) => {
      const file = join(folder, `${at}.json`);
      writeFileSync(file, JSON.stringify({ goal, ...answerKey() }));
      return file;
    });
    const script = fileURLToPath(new URL('readings.mjs', import.meta.url));
    const { status, stdout } = spawnSync(process.execPath, [script, 'check', ...files], { encoding: 'utf8' });
    assert.equal(status, 0);
    assert.match(stdout, /Make every gap longer\./);
    assert.match(stdout, /Cut the talking\./);
    assert.match(stdout, /^goals: not compared/m);
    assert.doesNotMatch(stdout, /^readings: ok/m);
  } finally {
    rmSync(folder, { recursive: true });
  }
});

test('next: the command refuses a brief that lost a requirement and still shows what a person must judge', () => {
  const folder = mkdtempSync(join(tmpdir(), 'brief-next-'));
  try {
    const { next } = corrected();
    next.required.splice(1, 1);
    const file = join(folder, 'next.json');
    writeFileSync(file, JSON.stringify(next));
    const [script, ...cases] = ['check.mjs', 'cases/pauses.json', 'cases/pauses-correction.json'].map((path) => fileURLToPath(new URL(path, import.meta.url)));
    const { status, stdout } = spawnSync(process.execPath, [script, 'next', ...cases, file], { encoding: 'utf8' });
    assert.equal(status, 1);
    assert.match(stdout, /lost at R2/);
    for (const text of [next.exceptions[0].text, next.terms[0].breaks]) assert.ok(stdout.includes(`is:  ${JSON.stringify(text)}`), stdout);
    assert.ok(stdout.includes(`was: ${JSON.stringify(read('pauses').brief.exceptions[0].text)}`), stdout);
  } finally {
    rmSync(folder, { recursive: true });
  }
});

test('the committed packets are the ones this brief makes', () => {
  for (const [path, text] of Object.entries(packets())) assert.equal(readFileSync(new URL(path, import.meta.url), 'utf8'), text, path);
});
