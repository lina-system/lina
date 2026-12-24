// Checks a brief against what the person said, and the next worker's brief against the original.
// Usage: node check.mjs brief <case.json>...
//        node check.mjs next <case.json> <correction.json> <next-brief.json>
// Prints one line per problem, and each corrected item and changed term for a person to judge.
// Exit codes: 0 no problem, though there may be changes to judge; 1 problems; 2 usage.
import { readFileSync } from 'node:fs';
import { isDeepStrictEqual } from 'node:util';
import { fileURLToPath } from 'node:url';

export const load = (path) => JSON.parse(readFileSync(path, 'utf8'));
export const isBlank = (text) => typeof text !== 'string' || !text.trim();

// Keys written twice in one object of valid JSON. Parsing keeps only the last value and says nothing.
export function repeatedKeys(text) {
  const left = new Map([['', -1]]); // the reviver also visits the whole value, under an empty key
  JSON.parse(text, function (key, value) {
    if (!Array.isArray(this)) left.set(key, (left.get(key) ?? 0) + 1);
    return value;
  });
  const repeated = new Set();
  // In valid JSON a string is a key exactly when a colon follows it.
  for (const [, string, colon] of text.matchAll(/("(?:[^"\\]|\\.)*")\s*(:?)/g)) {
    if (!colon) continue;
    const key = JSON.parse(string);
    left.set(key, (left.get(key) ?? 0) - 1);
    if (left.get(key) < 0) repeated.add(key);
  }
  return [...repeated].map((key) => ({ code: 'repeated-key', at: key, why: 'it is written twice, and only the last value would count' }));
}

const TEXTS = ['title', 'success', 'wants', 'opens'];
const LISTS = ['said', 'required', 'exceptions', 'references', 'techniques', 'open', 'unknown', 'checked', 'terms', 'questions'];
const ITEMS = ['required', 'exceptions', 'references', 'techniques', 'open', 'unknown'];
const MAY_OPEN = { inspiration: ['none'], trial: ['none', 'trial'], finished: ['none', 'trial', 'production'] };

const textOf = (item) => item.text ?? item.what;
export const itemsOf = (brief) => ITEMS.flatMap((section) => brief[section].map((item) => ({ section, item })));

// Why a decision's source cannot carry it, or undefined when the person did say it.
function sourceProblem(brief, from) {
  const said = brief.said.find(({ id }) => id === from?.id);
  if (said?.kind === 'suggestion' || brief.techniques.some(({ id }) => id === from?.id)) return 'suggestion-as-decision';
  if (brief.references.some(({ id }) => id === from?.id)) return 'reference-as-decision';
  if (brief.unknown.some(({ id }) => id === from?.id)) return 'unknown-as-decision';
  if (!said) return 'no-source';
  if (!from.quote || !said.text.includes(from.quote)) return 'misquoted';
  return undefined;
}

export function checkBrief(brief, input) {
  const missing = [...TEXTS.filter((key) => isBlank(brief[key])), ...LISTS.filter((key) => !Array.isArray(brief[key]))];
  if (brief.required?.length === 0) missing.push('required');
  for (const key of ['what', 'who', 'when']) if (isBlank(brief.action?.[key])) missing.push(`action.${key}`);
  if (missing.length) return missing.map((key) => ({ code: 'missing-part', at: key, why: `the brief has no ${key}` }));

  const problems = [];
  const add = (code, at, why) => problems.push({ code, at, why });

  if (!isDeepStrictEqual(brief.said, input.said)) add('words-changed', 'said', 'the original words are not kept as they were said');
  if (!isDeepStrictEqual(brief.attempt, input.attempt)) add('attempt-changed', 'attempt', 'the earlier attempt is not kept as it was told');

  const ids = itemsOf(brief).map(({ item }) => item.id);
  for (const id of new Set(ids.filter((id, at) => ids.indexOf(id) !== at))) add('in-two-places', id, 'one item stands in two parts of the brief');
  for (const id of ids.filter((id) => Object.hasOwn(brief, id))) add('named-like-a-field', id, 'a correction that names it could mean the item or the field');
  for (const { item } of itemsOf(brief)) if (isBlank(textOf(item))) add('no-text', item.id, 'it does not say what it is');

  for (const item of [...brief.required, ...brief.exceptions]) {
    const code = sourceProblem(brief, item.from);
    if (code) add(code, item.id, `"${item.text}" is not something the person decided`);
  }
  for (const item of brief.open) {
    const code = item.settle ? undefined : sourceProblem(brief, item.from);
    if (code) add(code, item.id, 'an open choice needs the words that left it open or how it will be settled');
  }

  for (const { id } of input.references) {
    if (!brief.references.some((kept) => kept.id === id)) add('reference-lost', id, 'the brief does not list this reference');
  }
  for (const { id, available } of input.material) {
    if (!available && !brief.unknown.some((kept) => kept.id === id)) add('unavailable-not-marked', id, 'this source could not be read and the brief does not say so');
  }

  for (const kind of ['example', 'failure', 'earlier']) {
    if (!brief.checked.some((look) => look.kind === kind && !isBlank(look.what) && !isBlank(look.found))) add('not-looked-first', kind, 'an example, a common failure and an earlier approach come before questions');
  }
  for (const { word, means, example, breaks } of brief.terms) {
    if ([means, example, breaks].some(isBlank)) add('term-not-explained', word, 'a term needs a plain meaning, an example and where the comparison breaks');
  }

  if (!Object.hasOwn(MAY_OPEN, brief.wants)) add('unknown-want', 'wants', `"${brief.wants}" is not inspiration, trial or finished`);
  else if (!MAY_OPEN[brief.wants].includes(brief.opens)) add('opens-too-much', 'opens', `a request for ${brief.wants} cannot open ${brief.opens}`);

  for (const question of brief.questions) {
    const changes = new Set(question.answers.map((answer) => answer.changes));
    if (changes.size < 2 || changes.size < question.answers.length) add('question-changes-nothing', question.id, 'two answers lead to the same outcome');
    if (!question.checked) add('question-not-checked', question.id, 'it does not say which evidence failed to settle it');
    if (brief.open.some(({ id }) => id === question.about)) add('question-on-open-choice', question.id, 'the person left this choice open');
    // docs/core/goals.md: an ordinary question carries a recommendation, a judgement carries none.
    const recommended = question.answers.some(({ answer }) => answer === question.recommend);
    if (question.kind === 'judgement' ? 'recommend' in question : !recommended) {
      add('recommendation-rule', question.id, 'an ordinary question recommends one of its answers and a judgement recommends none');
    }
  }
  return problems;
}

// The next worker's brief after a correction: the corrected items cite it, everything else is as it was.
// A term whose explanation changed is no problem here: changesToJudge shows it.
export function compareBriefs(original, next, correction) {
  const problems = [];
  const add = (code, at, why) => problems.push({ code, at, why });

  if (!isDeepStrictEqual(next.said, [...original.said, correction.said])) {
    add('words-changed', 'said', 'the next brief must hold the original words and then the correction');
  }
  for (const key of Object.keys({ ...original, ...next })) {
    if (key === 'said' || ITEMS.includes(key) || correction.changes.includes(key)) continue;
    const [was, is] = [original, next].map((brief) => (key === 'terms' ? brief.terms.map(({ word }) => word) : brief[key]));
    if (!isDeepStrictEqual(is, was)) add('altered', key, 'the correction did not touch this');
  }

  const after = new Map(itemsOf(next).map((entry) => [entry.item.id, entry]));
  const before = new Set();
  for (const { section, item } of itemsOf(original)) {
    before.add(item.id);
    const kept = after.get(item.id);
    if (!kept) add('lost', item.id, `"${textOf(item)}" is gone`);
    else if (kept.section !== section) add('moved', item.id, `it was under ${section} and is now under ${kept.section}`);
    else if (correction.changes.includes(item.id)) {
      const { from } = kept.item;
      if (from?.id !== correction.said.id || !from.quote || !correction.said.text.includes(from.quote) || kept.item.text === item.text) {
        add('correction-not-applied', item.id, 'it does not follow the words of the correction');
      }
    } else if (!isDeepStrictEqual(kept.item, item)) add('altered', item.id, 'the correction did not touch this');
  }
  for (const id of after.keys()) {
    if (!before.has(id) && !correction.changes.includes(id)) add('added', id, 'neither the original nor the correction has it');
  }
  return problems;
}

// Whether a corrected item says what the person now means, and whether a changed explanation is right, only a person can tell.
export function changesToJudge(original, next, correction) {
  const changed = (name, was, is) => Object.keys({ ...was, ...is }).filter((key) => is && !isDeepStrictEqual(is[key], was[key]))
    .map((key) => ({ at: `${name}, ${key}`, was: was[key], is: is[key] }));
  const [before, after] = [original, next].map((brief) => new Map(itemsOf(brief).map(({ item }) => [item.id, item])));
  // A field or a new item that the correction names is shown whole. The words and the lists have checks of their own.
  const whole = correction.changes.filter((name) => !before.has(name) && !['said', ...ITEMS].includes(name))
    .map((name) => ({ at: name, was: original[name], is: after.get(name) ?? next[name] }));
  return [
    ...[...before.values()].filter(({ id }) => correction.changes.includes(id)).flatMap((item) => changed(item.id, item, after.get(item.id))),
    ...whole.filter(({ was, is }) => !isDeepStrictEqual(is, was)),
    ...original.terms.flatMap((was) => changed(was.word, was, next.terms.find(({ word }) => word === was.word))),
  ];
}

// Takes the text of the next brief, because parsing drops a repeated key.
export function checkNext({ brief, input }, correction, text) {
  const next = JSON.parse(text);
  const problems = [...repeatedKeys(text), ...checkBrief(next, { ...input, said: [...input.said, correction.said] })];
  if (problems.some(({ code }) => code === 'missing-part')) return { problems, toJudge: [] }; // too little to compare
  return { problems: [...problems, ...compareBriefs(brief, next, correction)], toJudge: changesToJudge(brief, next, correction) };
}

export function report(name, problems) {
  console.log(problems.length ? problems.map(({ code, at, why }) => `${name}: ${code} at ${at}: ${why}`).join('\n') : `${name}: ok`);
  if (problems.length) process.exitCode = 1;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [command, ...files] = process.argv.slice(2);
  if (command === 'brief' && files.length) {
    for (const file of files) {
      const { brief, input } = load(file);
      report(file, checkBrief(brief, input));
    }
  } else if (command === 'next' && files.length === 3) {
    const { problems, toJudge } = checkNext(load(files[0]), load(files[1]), readFileSync(files[2], 'utf8'));
    for (const { at, was, is } of toJudge) console.log(`for a person to judge, ${at}\n  was: ${JSON.stringify(was)}\n  is:  ${JSON.stringify(is)}`);
    report(toJudge.length ? `${files[2]}, apart from the changes above` : files[2], problems);
  } else {
    console.error('usage: node check.mjs brief <case.json>... | next <case.json> <correction.json> <next-brief.json>');
    process.exitCode = 2;
  }
}
