// Checks a whole study: the comparison, the experiments, the choice and the finished artifact.
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { Worker } from 'node:worker_threads';
import { same } from '../correction/judge.mjs';
import { createRecord, supersede } from '../correction/record.mjs';
import { runInOrder } from './order.mjs';
import { feasibility, onCopy, tryOut } from './trial.mjs';

function need(ok, problem) {
  if (!ok) throw new Error(`invalid study: ${problem}`);
}

function validate(study) {
  const { ask, question, success, representation, action, interaction, alternatives, recommendation } = study;
  need(['inspiration', 'result'].includes(ask), 'ask is "inspiration" or "result"');
  need(question && success, 'it needs a question and an example of success');
  need(representation?.uses && representation.because, 'it needs a representation and why it suits the question');
  need(alternatives.every(({ id, approach, dir }) => id && approach && dir), 'an alternative needs an id, an approach and a folder');

  const turn = action.events.findIndex(({ mark }) => mark === interaction.turn);
  need(turn >= 0, `the interaction check turns at the unknown mark "${interaction.turn}"`);
  need(interaction.instead.length > 0 && interaction.instead.every(({ t }, i) => t === action.events[turn + 1 + i]?.t),
    'the other input has to come at the same moments as the action');

  need(['higher', 'lower'].includes(interaction.becomes), 'the interaction check has to say if the other input makes the watched value "higher" or "lower"');

  need(Array.isArray(study.triedBy ?? []), 'triedBy is a list of names');
  need(!(study.settled && study.choice), 'a direction is either settled beforehand or chosen after comparing');
  const picked = study.settled ?? study.choice;
  if (picked) {
    need(picked.by && picked.words, 'a choice needs the person and their exact words');
    need(picked.by !== recommendation?.by, 'a recommendation is not the person\'s choice');
    need([study, ...(study.corrections ?? []), ...(study.triedBy ?? []).map((by) => ({ by }))].some(({ by }) => by === picked.by),
      `"${picked.by}" chose, but gave no instruction here and is not in triedBy`);
  }
  const ids = alternatives.map(({ id }) => id);
  for (const named of [picked, recommendation, ...(study.experiments ?? []).map(({ on }) => ({ id: on })),
    ...(study.unexpected ?? []).map(({ on }) => ({ id: on }))]) {
    need(!named || ids.includes(named.id), `there is no alternative "${named?.id}"`);
  }
  return study;
}

const inThread = (workerData) => new Promise((resolve, reject) => {
  const worker = new Worker(new URL('./trial-worker.mjs', import.meta.url), { workerData });
  worker.once('message', resolve);
  worker.once('error', reject);
});

const problems = ({ answers, conditions }) => [
  ...(answers.verdict === 'met' ? [] : [`answers the hand: ${answers.reason}`]),
  ...conditions.filter(({ verdict }) => verdict !== 'met').map(({ id, reason }) => `${id}: ${reason}`),
];

/** Every call runs everything again. Nothing is read from an earlier report. */
export async function checkStudy(file, { limit = 4 } = {}) {
  const study = validate(JSON.parse(readFileSync(file, 'utf8')));
  const at = (dir) => resolve(dirname(file), dir);
  for (const { id, dir, picture } of study.alternatives) {
    need(existsSync(join(at(dir), picture ?? 'artifact.mjs')), `"${id}" has no ${picture ?? 'artifact.mjs, and names no picture'}`);
  }
  const { ask, settled, interaction, recommendation, leftOut = [], unexpected = [] } = study;
  const first = onCopy(at(study.original), {}, (copy) => createRecord(study, copy));
  const record = (study.corrections ?? []).reduce(supersede, first);
  const folderOf = (id) => at(study.alternatives.find((alternative) => alternative.id === id).dir);

  const picked = settled ?? study.choice;
  const compared = settled ? [] : study.alternatives;
  const experiments = settled ? [] : study.experiments ?? [];
  const named = (kind, id) => `${kind} ${id}`;
  const results = await runInOrder([
    { id: 'original', dir: at(study.original) },
    ...compared.map(({ id, dir }) => ({ id: named('alternative', id), dir: at(dir) })),
    ...experiments.map(({ id, on, after, set }) => ({
      id: named('experiment', id), dir: folderOf(on), set, after: after && named('experiment', after),
    })),
    ...unexpected.map(({ id, on, set }) => ({ id: named('unexpected', id), dir: folderOf(on), set })),
    ...(picked ? [{ id: 'chosen', dir: folderOf(picked.id), set: picked.set }] : []),
    ...(study.finished ? [{ id: 'finished', dir: at(study.finished) }] : []),
  ], ({ dir, values }) => inThread({ record, interaction, dir, values }), limit);

  const summary = (id) => {
    const { works, values, answers, conditions, error } = results.get(id);
    return { works, values, problems: problems({ answers, conditions }), shown: answers.paths, error };
  };
  const answersOf = (key) => results.get(key).answers;
  const bytes = ({ dir, picture }) => readFileSync(join(at(dir), picture));
  const alternatives = compared.map((alternative, i) => {
    const { id, approach, picture } = alternative;
    const result = summary(named('alternative', id));
    const { verdict, reason } = answersOf(named('alternative', id));
    // The same movement for both inputs is the same approach in other colours. So is the same picture file. A picture
    // counts as movement only if it answers the hand, whichever of the two comes first.
    const earlier = [{ id: 'original', key: 'original' }, ...compared.slice(0, i)
      .filter((other) => !other.picture || answersOf(named('alternative', other.id)).verdict === 'met').map((other) => ({ id: other.id, key: named('alternative', other.id) }))];
    const twin = ((picture ? verdict === 'met' : reason !== 'missing-observation') && earlier.find(({ key }) => same(answersOf(key).paths, result.shown)))
      || (picture && compared.slice(0, i).find((other) => other.picture && bytes(other).equals(bytes(alternative))));
    const answers = verdict === 'met';
    return {
      id, approach, showsNothing: !picture && reason === 'missing-observation', label: answers ? 'working study' : 'study that does not answer the hand', sameAs: twin ? twin.id : undefined, ...result,
    };
  });
  const left = leftOut.map(({ id, claim, probe, reason }) => ({ id, claim, reason, check: feasibility(probe, probe && at(probe.dir)) }));

  const missing = [];
  if (!settled) {
    for (const { id, sameAs, showsNothing, error } of alternatives) {
      if (sameAs) missing.push(`"${id}" shows the same as "${sameAs}" in this action: change the action so that they differ, or leave one out`);
      if (showsNothing) missing.push(`"${id}" could not be compared: ${error ?? 'it did not show the watched value as a number every time'}`);
    }
    if (alternatives.filter(({ sameAs, label }) => !sameAs && (ask === 'inspiration' || label === 'working study')).length < 2) {
      missing.push('an open question needs at least two approaches to compare');
    }
  }
  for (const { id, check, reason } of left) {
    if (check.verdict === 'untried') {
      missing.push(check.conditions ? `"${id}" was called impossible, but its check did not run: ${check.error ?? 'it showed nothing to judge'}`
        : `"${id}" was called impossible without a check`);
    }
    if (check.verdict === 'works' && !reason) missing.push(`"${id}" was called impossible, but a small check works`);
  }
  if (ask === 'result') {
    if (!picked) missing.push('the person has not chosen');
    if (picked && !results.get('chosen').works) missing.push(`the chosen version fails: ${summary('chosen').problems.join(', ')}`);
    if (!study.finished) missing.push('there is no finished artifact to use');
    else if (!results.get('finished').works) missing.push(`the finished artifact fails: ${summary('finished').problems.join(', ')}`);
    else if (picked && !same(summary('finished').shown, summary('chosen').shown)) {
      missing.push('the finished artifact no longer moves like the chosen version');
    }
  }

  const versions = ['original', 'chosen', 'finished'].filter((id) => results.has(id));
  return {
    question: study.question,
    ends: missing.length ? 'not finished' : ask === 'inspiration' ? 'labelled studies' : 'usable result',
    missing,
    comparison: settled ? 'skipped: the direction was settled' : 'run',
    alternatives,
    leftOut: left,
    experiments: experiments.map(({ id, on, after }) => ({ id, on, after, ...summary(named('experiment', id)) })),
    unexpected: unexpected.map(({ id, says, on }) => {
      const result = summary(named('unexpected', id));
      return { id, says, on, carriedForward: result.works, ...result };
    }),
    recommendation,
    choice: picked,
    sameAction: record.choices.filter(({ kind }) => kind !== 'open').map(({ id, says }) => ({
      id, says, ...Object.fromEntries(versions.map((version) =>
        [version, results.get(version).conditions.find((condition) => condition.id === id).verdict])),
    })),
  };
}
