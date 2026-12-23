// Tries an artifact on a private copy: the constraints, and whether it answers the hand at all.
import { copyFileSync, cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative, resolve } from 'node:path';
import { judge, same } from '../correction/judge.mjs';
import { capture, revisionOf } from '../shared/runner.mjs';
import { tuning } from './session.mjs';

/** Writes the artifact with these control values to a new folder. The only way a trial value outlives its trial. */
export function keep(dir, values, into) {
  let controls;
  if (Object.keys(values).length > 0) {
    controls = JSON.parse(readFileSync(join(dir, 'controls.json'), 'utf8'));
    const tuned = tuning(controls);
    for (const [name, value] of Object.entries(values)) tuned.set(name, value);
    for (const [name, value] of Object.entries(tuned.values)) controls[name].value = value;
  }
  // Made absolute once, before the folder is made: the system and resolve() read a link followed by `..` differently.
  into = resolve(into);
  mkdirSync(into);
  try {
    // Both absolute: otherwise cpSync does not notice a folder inside the artifact and copies it into itself without end.
    cpSync(realpathSync(dir), into, { recursive: true });
    // A copied link would write through to the original, and the `dereference` of cpSync leaves nested links alone.
    for (const entry of readdirSync(into, { recursive: true, withFileTypes: true })) {
      if (!entry.isSymbolicLink()) continue;
      const link = join(entry.parentPath, entry.name);
      rmSync(link);
      copyFileSync(join(dir, relative(into, link)), link);
    }
    if (controls) writeFileSync(join(into, 'controls.json'), `${JSON.stringify(controls, null, 2)}\n`);
  } catch (error) {
    rmSync(into, { recursive: true });
    throw error;
  }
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
 * the same thing both times, however well it matches the action it was made for. A fake that stops or breaks off when
 * the hand does something else differs too, so the watched value also has to go the way the new input pushes it.
 */
function answersTheHand(dir, action, evidence, { watch, turn, instead, becomes }) {
  const turnStep = evidence.steps.findIndex(({ mark }) => mark === turn);
  const other = capture(dir, { ...action, events: [...action.events.slice(0, turnStep), ...instead] });
  const shown = ({ steps }) => steps.map(({ state }) => state[watch]);
  const paths = { asPlayed: shown(evidence), instead: shown(other) };
  const unmet = (reason) => ({ verdict: 'unmet', reason, paths });

  const again = capture(dir, action);
  const error = evidence.error ?? other.error ?? again.error;
  // Only numbers go higher or lower. JSON turns NaN and Infinity into null.
  if (error || [...paths.asPlayed, ...paths.instead].some((value) => typeof value !== 'number')) return { ...unmet('missing-observation'), detail: error };
  if (!same(again.steps, evidence.steps)) return unmet('not-repeatable');
  const after = (path) => path.slice(turnStep + 1, turnStep + 1 + instead.length);
  if (same(after(paths.asPlayed), after(paths.instead))) return unmet('same-either-way');
  const [was, is] = [paths.instead[turnStep], paths.instead[turnStep + instead.length]];
  return !same(was, is) && (becomes === 'higher') === (is > was) ? { verdict: 'met', paths } : unmet('does-not-follow');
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

/** "Impossible" is never an answer: a claim is untried, or a small check worked, or that one check did not. A check that broke or showed nothing tried nothing. */
export function feasibility(probe, dir) {
  if (!probe) return { verdict: 'untried' };
  const { action, choices } = probe;
  const record = { source: {}, action, choices, corrections: [], assumptions: [], preferences: [] };
  const report = onCopy(dir, {}, (copy) => judge(record, { candidate: capture(copy, action), revision: revisionOf(copy) }));
  const broke = report.error || report.conditions.some(({ reason }) => reason === 'missing-observation');
  return { verdict: report.applied ? 'works' : broke ? 'untried' : 'this-check-did-not-work', error: report.error, conditions: report.conditions };
}
