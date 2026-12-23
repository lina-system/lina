// Tries an artifact on a private copy: the constraints, and whether it answers the hand at all.
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { judge } from '../correction/judge.mjs';
import { capture, revisionOf } from '../shared/runner.mjs';
import { tuning } from './session.mjs';

/** Writes the artifact with these control values to a new folder. The only way a trial value outlives its trial. */
export function keep(dir, values, into) {
  mkdirSync(into);
  cpSync(dir, into, { recursive: true });
  if (Object.keys(values).length === 0) return;
  const file = join(into, 'controls.json');
  const controls = JSON.parse(readFileSync(file, 'utf8'));
  const tuned = tuning(controls);
  for (const [name, value] of Object.entries(values)) tuned.set(name, value);
  for (const [name, value] of Object.entries(tuned.values)) controls[name].value = value;
  writeFileSync(file, `${JSON.stringify(controls, null, 2)}\n`);
}

/** An artifact runs as ordinary code, so it gets a copy: what it writes beside itself goes away with the trial. */
export function onCopy(dir, values, use) {
  const temp = mkdtempSync(join(tmpdir(), 'design-trial-'));
  try {
    const copy = join(temp, 'artifact');
    keep(dir, values, copy);
    return use(copy);
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

/**
 * Plays the action up to `turn`, then something else at the same moments. A picture or a recording shows
 * the same thing both times, however well it matches the action it was made for.
 */
function answersTheHand(dir, action, evidence, { watch, turn, instead }) {
  const turnStep = evidence.steps.findIndex(({ mark }) => mark === turn);
  const other = capture(dir, { ...action, events: [...action.events.slice(0, turnStep), ...instead] });
  const shown = ({ steps }) => steps.map(({ state }) => state[watch]);
  const paths = { asPlayed: shown(evidence), instead: shown(other) };
  const unmet = (reason) => ({ verdict: 'unmet', reason, paths });

  const error = evidence.error ?? other.error;
  if (error || [...paths.asPlayed, ...paths.instead].includes(undefined)) return { ...unmet('missing-observation'), detail: error };
  if (!isDeepStrictEqual(capture(dir, action).steps, evidence.steps)) return unmet('not-repeatable');
  const after = (path) => path.slice(turnStep + 1, turnStep + 1 + instead.length);
  return isDeepStrictEqual(after(paths.asPlayed), after(paths.instead)) ? unmet('same-either-way') : { verdict: 'met', paths };
}

/** One trial of one version against the record's conditions and the interaction check. */
export function tryOut(record, interaction, dir, values = {}) {
  return onCopy(dir, values, (copy) => {
    const evidence = capture(copy, record.action);
    const answers = answersTheHand(copy, record.action, evidence, interaction);
    const { applied, error, conditions } = judge(record, { candidate: evidence, revision: revisionOf(copy) });
    return { works: applied && answers.verdict === 'met', error, answers, conditions };
  });
}

/** "Impossible" is never an answer: a claim is untried, or a small check worked, or that one check did not. */
export function feasibility(probe, dir) {
  if (!probe) return { verdict: 'untried' };
  const { action, choices } = probe;
  const record = { source: {}, action, choices, corrections: [], assumptions: [], preferences: [] };
  const report = onCopy(dir, {}, (copy) => judge(record, { candidate: capture(copy, action), revision: revisionOf(copy) }));
  return { verdict: report.applied ? 'works' : 'this-check-did-not-work', error: report.error, conditions: report.conditions };
}
