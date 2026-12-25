// Where an experiment stands, worked out from saved replays every time and never stored.
import { isDeepStrictEqual } from 'node:util';
import { judge, MEASURES } from '../correction/judge.mjs';

/** The rows of the recurring task that ended wrong, or undefined when the replay did not get that far. */
function wrongRows(record, evidence) {
  const { to, effect } = record.choices.find(({ id }) => id === record.experiment.task.choice);
  const end = evidence.steps.find(({ mark }) => mark === to);
  if (!end || evidence.error) return undefined;
  return effect.flatMap(({ path, becomes: { value } }) => {
    const seen = path.split('.').reduce((at, key) => at?.[key], end.state);
    return Object.keys(value).filter((row) => !isDeepStrictEqual(seen?.[row], value[row]));
  });
}

function proxyValue(evidence, { path, as, from, to }) {
  const [first, last] = [from, to].map((mark) => evidence.steps.findIndex((step) => step.mark === mark));
  if (first < 0 || last < 0 || evidence.error) return undefined;
  return MEASURES[as](evidence.steps.slice(first, last + 1), path);
}

/** One replay, judged against the corrections as they read now. */
export function assess(record, evidence) {
  const report = judge(record, { candidate: evidence, revision: evidence.revision });
  return {
    wrong: wrongRows(record, evidence),
    proxies: Object.fromEntries(record.experiment.proxies.map(({ id, measure }) => [id, proxyValue(evidence, measure)])),
    unmet: report.conditions.filter(({ verdict }) => verdict !== 'met').map(({ id, says, reason }) => ({ id, says, reason })),
  };
}

function compare(value, against, better) {
  if (value === undefined) return 'not-measured';
  if (against === undefined) return 'better';
  if (value === against) return 'same';
  return (better === 'lower') === (value < against) ? 'better' : 'worse';
}

/** The task and every proxy, each compared on its own. Only the task decides. */
export function against(record, row, reference) {
  const outcome = compare(row.wrong?.length, reference.wrong?.length, 'lower');
  const proxies = Object.fromEntries(record.experiment.proxies.map(({ id, better }) =>
    [id, compare(row.proxies[id], reference.proxies[id], better)]));
  return { version: reference.version, outcome, proxies, misleading: outcome === 'worse' && Object.values(proxies).includes('better') };
}

const beats = (outcome, row, best) => outcome === 'better' || (outcome === 'same' && row.unmet.length < best.unmet.length);

/** The baseline and every finished try, in order, each compared with the best version before it. */
function results(record) {
  const [baseline] = record.experiment.versions;
  const rows = [{ version: baseline.id, ...assess(record, record.source.evidence) }];
  let [best] = rows;
  for (const [attempt, tried] of record.attempts.entries()) {
    if (tried.kind !== 'try' || tried.state !== 'finished') continue;
    const row = { version: tried.version, attempt, premise: tried.premise, ...assess(record, tried.evidence) };
    row.against = against(record, row, best);
    rows.push(row);
    if (beats(row.against.outcome, row, best)) best = row;
  }
  return { rows, best };
}

/** Tries of one premise since it was last tested that did not improve the task, counted from the latest back. */
function stuck(record, rows, premise) {
  const tested = record.attempts.findLastIndex((attempt) =>
    attempt.kind === 'premise-test' && attempt.premise === premise && attempt.state === 'finished');
  const tries = rows.filter((row) => row.premise === premise && row.attempt > tested);
  return tries.length - 1 - tries.findLastIndex((row) => row.against.outcome === 'better');
}

/**
 * `reached` needs a finished replay with no wrong row and no unmet condition. Every other ending
 * keeps the best verified version and what it does not meet.
 */
export function standing(record) {
  const { stop, premises, end } = record.experiment;
  const { rows, best } = results(record);
  const plateaus = premises.filter(({ id }) => stuck(record, rows, id) >= stop.plateau).map(({ id }) => id);
  const reached = best.wrong?.length === 0 && best.unmet.length === 0;
  const state = reached ? 'reached' : end ? 'ended'
    : record.attempts.length >= stop.attempts ? 'out-of-attempts' : plateaus.length ? 'plateau' : 'open';
  return { state, plateaus, attemptsLeft: Math.max(0, stop.attempts - record.attempts.length), best, rows };
}
