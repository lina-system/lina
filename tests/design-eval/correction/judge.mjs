// Judges every condition of a correction on its own, from replayed observations only.
import { digest } from '../shared/runner.mjs';

const unmet = (reason, detail, measured) => ({ verdict: 'unmet', reason, detail, measured });
const met = (measured) => ({ verdict: 'met', measured });

class Missing extends Error {}

function read(step, path) {
  const value = path.split('.').reduce((at, key) => at?.[key], step.state);
  // JSON turns NaN and Infinity into null, so null is no reading either.
  if (value === undefined || value === null) throw new Missing(`no "${path}" at t=${step.t}`);
  return value;
}

function typed(type, step, path) {
  const value = read(step, path);
  if (typeof value !== type) throw new Missing(`"${path}" at t=${step.t} is not a ${type}`);
  return value;
}

const number = (step, path) => typed('number', step, path);

function stepAt(evidence, mark) {
  const index = evidence.steps.findIndex((step) => step.mark === mark);
  if (index < 0) throw new Missing(`"${mark}" was not reached${evidence.error ? `: ${evidence.error}` : ''}`);
  return index;
}

export const MEASURES = {
  last: (steps, path) => read(steps.at(-1), path),
  trace: (steps, path) => steps.map((step) => read(step, path)),
  peak: (steps, path) => Math.max(...steps.map((step) => Math.abs(number(step, path)))),
  // Milliseconds during which the value was true.
  time: (steps, path) => steps.reduce(
    (total, step, i) => total + (typed('boolean', step, path) && i + 1 < steps.length ? steps[i + 1].t - step.t : 0), 0),
};

function measure(evidence, { path, as, from, to }) {
  return MEASURES[as](evidence.steps.slice(stepAt(evidence, from), stepAt(evidence, to) + 1), path);
}

// Saved evidence may be read by another Node build, whose Math functions can differ in the last bit.
export function same(a, b) {
  if (typeof a === 'number' && typeof b === 'number') {
    return Math.abs(a - b) <= 1e-9 * Math.max(1, Math.abs(a), Math.abs(b));
  }
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return a === b;
  const keys = Object.keys(a);
  return Array.isArray(a) === Array.isArray(b) && keys.length === Object.keys(b).length && keys.every((key) => key in b && same(a[key], b[key]));
}

function preserve(choice, runs) {
  const measured = { candidate: measure(runs.candidate, choice.measure), baseline: measure(runs.baseline, choice.measure) };
  return same(measured.candidate, measured.baseline)
    ? met(measured) : unmet('broken-preserved', `${choice.measure.path} differs from the baseline`, measured);
}

function amount(evidence, what) {
  const value = measure(evidence, what);
  if (typeof value !== 'number') throw new Missing(`"${what.path}" is not a number`);
  return value;
}

function change({ measure: what, relation, to }, runs) {
  const candidate = amount(runs.candidate, what);
  const [name, against] = to === 'baseline' ? ['baseline', amount(runs.baseline, what)]
    : to.measure ? [to.measure.path, amount(runs.candidate, to.measure)] : ['value', to.value];
  const measured = { candidate, [name]: against };
  if (!same(candidate, against) && (relation === 'below') === (candidate < against)) return met(measured);
  const reason = to !== 'baseline' ? 'relation-not-met' : same(candidate, against) ? 'unchanged' : 'reversed';
  return unmet(reason, `${what.path} should be ${relation} ${name}`, measured);
}

function happened(effect, before, after) {
  return effect.map(({ path, becomes }) => {
    if (typeof becomes === 'object') return same(read(after, path), becomes.value);
    const [was, is] = [number(before, path), number(after, path)];
    return !same(was, is) && (becomes === 'higher') === (is > was);
  }).every(Boolean);
}

function outcome(choice, runs, outcomes) {
  const [before, after] = [choice.from, choice.to].map((mark) => runs.candidate.steps[stepAt(runs.candidate, mark)]);
  const seen = outcomes.filter((other) => happened(other.effect, before, after)).map((other) => other.id);
  const others = seen.filter((id) => id !== choice.id);
  const measured = { effects: seen };
  if (!seen.includes(choice.id)) {
    return others.length ? unmet('swapped-outcome', `had the effect of ${others.join(', ')}`, measured)
      : unmet('absent-outcome', 'had no declared effect', measured);
  }
  return others.length ? unmet('mixed-outcome', `also had the effect of ${others.join(', ')}`, measured) : met(measured);
}

const JUDGES = { preserve, change, outcome };

/** Why this evidence cannot speak for `revision` and `action`, or undefined when it can. */
function unusable(name, evidence, revision, action) {
  if (evidence?.kind !== 'replay' || !Array.isArray(evidence.steps)) {
    return unmet('missing-observation', `${name}: ${evidence?.kind ?? 'nothing'} is not a replay of the action`);
  }
  if (evidence.revision !== revision) return unmet('stale', `${name}: evidence is from another revision`);
  if (evidence.action !== action) return unmet('stale', `${name}: evidence is from another action`);
}

/**
 * `revision` is the candidate's revision now, not the one its evidence claims.
 * Preferences and assumptions are reported beside the conditions and never change a verdict.
 */
export function judge(record, { candidate, revision }) {
  const baseline = record.source.evidence;
  const action = digest(record.action);
  const candidateProblem = unusable('candidate', candidate, revision, action);
  const baselineProblem = unusable('baseline', baseline, record.source.revision, action);
  const outcomes = record.choices.filter((choice) => choice.kind === 'outcome');
  const conditions = record.choices.filter((choice) => choice.kind !== 'open').map((choice) => {
    const { id, kind, says, correction } = choice;
    const about = { id, kind, says, correction };
    const usesBaseline = kind === 'preserve' || choice.to === 'baseline';
    const problem = candidateProblem ?? (usesBaseline ? baselineProblem : undefined);
    if (problem) return { ...about, ...problem };
    try {
      return { ...about, ...JUDGES[kind](choice, { baseline, candidate }, outcomes) };
    } catch (error) {
      if (!(error instanceof Missing)) throw error;
      return { ...about, ...unmet('missing-observation', error.message) };
    }
  });
  return {
    applied: !candidate?.error && conditions.every(({ verdict }) => verdict === 'met'),
    error: candidate?.error,
    instructions: record.corrections.map(({ by, instruction }) => ({ by, instruction })),
    conditions,
    open: record.choices.filter((choice) => choice.kind === 'open'),
    superseded: record.superseded,
    assumptions: record.assumptions,
    preferences: record.preferences,
  };
}
