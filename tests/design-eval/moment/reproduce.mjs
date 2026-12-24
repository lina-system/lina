// Repeats a recorded action on the real artifact, and turns it into a correction case for ../correction.
import { isDeepStrictEqual } from 'node:util';
import { createRecord } from '../correction/record.mjs';
import { capture, revisionOf } from '../shared/runner.mjs';
import { actionsOf, framesBetween, hiddenFrom } from './recording.mjs';

const eventsOf = (frames) => frames.slice(1).map(({ t, event }) => ({ t, ...event }));

/**
 * `observed` is what the recording shows; `replayed` is what the artifact did just now. The replay begins where the
 * recording does, so the action starts from the state that everything before it left behind.
 */
export function reproduce(recording, { from, to }, dir) {
  const lead = framesBetween(recording, 0, to);
  const observed = framesBetween(recording, from, to);
  const missing = (condition, detail, replayed) => ({ reproduced: false, missing: { condition, detail }, observed, replayed });

  if (recording.start === undefined) return missing('starting state', 'the recording does not say how the artifact was started');
  const hidden = hiddenFrom(recording);
  if (hidden <= to) return missing('permitted events', `a part from ${hidden} ms on is withheld`);
  if (revisionOf(dir) !== recording.artifact) return missing('artifact version', 'this is not the version that was recorded');

  const { steps, error } = capture(dir, { start: recording.start, events: eventsOf(lead) });
  const replayed = steps.filter(({ t }) => t >= from);
  const different = lead.findIndex(({ state }, i) => !isDeepStrictEqual(steps[i]?.state, state));
  if (different >= 0) {
    const { t, state } = lead[different];
    const keys = Object.keys(state).filter((key) => !isDeepStrictEqual(steps[different]?.state[key], state[key]));
    return missing(t < from ? 'starting state' : 'same behaviour',
      error ?? `at ${t} ms the recording shows another ${keys.join(', ')}`, replayed);
  }
  return { reproduced: true, observed, replayed };
}

/**
 * The correction record for one reproduced action. Every other action in the recording is held to what it did before:
 * `watch` is the state path that must not change there. An action the replay cannot reach is named in `notCompared`.
 */
export function correctionCase(recording, decision, comment, reference, dir, { watch, choices, assumptions }) {
  const marks = [decision.action, `${decision.action}-end`];
  for (const { id, kind, from, to, measure } of choices) {
    if (!['change', 'outcome'].includes(kind)) continue;
    const span = measure ?? { from, to };
    if (!marks.includes(span.from) || !marks.includes(span.to)) throw new Error(`"${id}" changes something other than ${decision.action}`);
  }
  const reachable = recording.frames.filter(({ t }) => t < hiddenFrom(recording));
  const actions = actionsOf(recording);
  const compared = actions.filter(({ to }) => to <= reachable.at(-1).t);
  const markAt = new Map(compared.flatMap(({ id, from, to }) => [[from, id], [to, `${id}-end`]]));
  const others = compared.filter(({ id }) => id !== decision.action);
  const record = createRecord({
    by: comment.speaker,
    instruction: comment.text,
    action: { start: recording.start, events: eventsOf(reachable).map((event) => ({ ...event, mark: markAt.get(event.t) })) },
    choices: [...choices, ...others.map(({ id, item }) => ({
      id: `${id}-unaffected`, kind: 'preserve', says: `The other action, on ${item}, does what it did before.`,
      measure: { path: watch, as: 'trace', from: id, to: `${id}-end` },
    }))],
    assumptions,
  }, dir);
  const notCompared = actions.filter((action) => !compared.includes(action)).map(({ id }) => id);
  return { ...record, moment: { ...reference, notCompared } };
}
