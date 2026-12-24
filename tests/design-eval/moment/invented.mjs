// Generates the invented recording. The people and their words are made up; the states are what the artifact did.
import { capture } from '../shared/runner.mjs';

// Two drags of the same length. The shelf is scrolled before the second one.
const EVENTS = [
  { t: 200, type: 'point', y: 40 },
  { t: 300, type: 'down', y: 40 },
  { t: 400, type: 'point', y: 90 },
  { t: 500, type: 'point', y: 140 },
  { t: 600, type: 'up', y: 140 },
  { t: 2200, type: 'scroll', by: 80 },
  { t: 2300, type: 'point', y: 240 },
  { t: 2400, type: 'down', y: 240 },
  { t: 2500, type: 'point', y: 290 },
  { t: 2600, type: 'point', y: 340 },
  { t: 2700, type: 'up', y: 340 },
  { t: 3600, type: 'point', y: 260 },
  { t: 6100, type: 'leave' },
];

export const SPEECH = [
  { id: 'felt-right', speaker: 'Nell Ashby', from: 700, to: 1900, text: 'This part felt right.' },
  { id: 'jumped', speaker: 'Nell Ashby', from: 3900, to: 5000, text: 'Then it jumped here.' },
  { id: 'unheard', speaker: 'Nell Ashby', from: 5200, to: 6000, inaudible: true },
  { id: 'there', speaker: 'Oren Pike', from: 6300, to: 7200, text: 'Was it meant to do that there?' },
];

export function inventRecording(dir, { start = {}, speech = SPEECH, withheld = [], to = 7200 } = {}) {
  const { revision, steps, error } = capture(dir, { start, events: EVENTS });
  if (error) throw new Error(`the artifact failed while it was recorded: ${error}`);
  return {
    id: 'shelf-session',
    artifact: revision,
    permission: { by: 'Nell Ashby', project: 'plant-shelf', from: 0, to, withheld },
    start,
    frames: steps.map(({ t, state }, i) => {
      if (i === 0) return { t, state };
      const { t: _, ...event } = EVENTS[i - 1];
      return { t, event, state };
    }),
    speech,
  };
}
