// The correction record: one JSON file that a fresh process can continue from.
import { readFileSync, renameSync, writeFileSync } from 'node:fs';
import { capture, revisionOf } from '../shared/runner.mjs';
import { judge, MEASURES } from './judge.mjs';

function check(ok, problem) {
  if (!ok) throw new Error(`invalid correction: ${problem}`);
}

function validate(record) {
  const { action, corrections, choices } = record;
  const marks = ['start', ...action.events.flatMap(({ mark }) => mark ?? [])];
  check(new Set(marks).size === marks.length, 'a mark names two moments');
  const span = (id, { from, to }) => {
    for (const mark of [from, to]) check(marks.includes(mark), `${id} names the unknown mark "${mark}"`);
    check(marks.indexOf(from) <= marks.indexOf(to), `${id} ends before it starts`);
  };
  const measure = (id, what) => {
    check(what?.path && Object.hasOwn(MEASURES, what.as), `${id} has no known measure`);
    span(id, what);
  };
  const kinds = {
    open() {},
    preserve: ({ id, measure: what }) => measure(id, what),
    change({ id, measure: what, relation, to }) {
      measure(id, what);
      check(['below', 'above'].includes(relation), `${id} has no known relation`);
      if (to?.measure) measure(id, to.measure);
      else check(to === 'baseline' || typeof to?.value === 'number', `${id} is compared with nothing`);
    },
    outcome(choice) {
      span(choice.id, choice);
      check(choice.effect?.length > 0 && choice.effect.every(({ path, becomes }) =>
        path && (['higher', 'lower'].includes(becomes) || becomes?.value !== undefined)), `${choice.id} has no known effect`);
    },
  };
  check(corrections.every(({ by, instruction }) => by && instruction), 'a correction needs its author and exact words');
  check(new Set(choices.map(({ id }) => id)).size === choices.length, 'two choices share an id');
  for (const choice of choices) {
    check(choice.id && choice.says && Object.hasOwn(kinds, choice.kind), `${choice.id} needs an id, a kind and what it says`);
    kinds[choice.kind](choice);
  }
  check(choices.some(({ kind }) => kind !== 'open'), 'nothing can be judged');
  return record;
}

/** A request is what a person asked for and how it was read; the record adds what the baseline did. */
export function createRecord({ by, instruction, action, choices, assumptions = [], preferences = [] }, dir) {
  const record = validate({
    source: { revision: revisionOf(dir) },
    action,
    corrections: [{ by, instruction }],
    choices: choices.map((choice) => ({ ...choice, correction: 0 })),
    superseded: [],
    assumptions,
    preferences,
    attempts: [],
  });
  record.source.evidence = capture(dir, action);
  check(!record.source.evidence.error, `the baseline failed: ${record.source.evidence.error}`);
  return record;
}

/** A later correction replaces the choices it names, by id, and leaves every other choice as it was. */
export function supersede(record, { by, instruction, choices, assumptions = [], preferences = [] }) {
  const correction = record.corrections.length;
  const next = new Map(choices.map((choice) => [choice.id, { ...choice, correction }]));
  for (const id of next.keys()) check(record.choices.some((choice) => choice.id === id), `there is no choice "${id}" to supersede`);
  return validate({
    ...record,
    corrections: [...record.corrections, { by, instruction }],
    choices: record.choices.map((choice) => next.get(choice.id) ?? choice),
    superseded: [...record.superseded, ...record.choices.filter(({ id }) => next.has(id))
      .map((choice) => ({ ...choice, supersededBy: correction }))],
    // An assumption about a replaced choice was a reading of words that no longer hold.
    assumptions: [...record.assumptions.filter(({ about }) => !next.has(about)), ...assumptions],
    preferences: [...record.preferences, ...preferences],
  });
}

export const readRecord = (file) => validate(JSON.parse(readFileSync(file, 'utf8')));

/** Renamed into place, so a process that stops here leaves the previous record whole. */
export function writeRecord(file, record) {
  writeFileSync(`${file}.next`, `${JSON.stringify(record, null, 2)}\n`);
  renameSync(`${file}.next`, file);
}

/**
 * Replays the action on the artifact as it is now and saves the result. A saved report is history:
 * whether the correction is applied comes only from the replay this call runs.
 */
export function resume(file, dir) {
  const record = readRecord(file);
  for (const earlier of record.attempts) if (earlier.state === 'started') earlier.state = 'stopped';
  const attempt = { state: 'started', revision: revisionOf(dir) };
  record.attempts.push(attempt);
  writeRecord(file, record);
  const candidate = capture(dir, record.action);
  const report = judge(record, { candidate, revision: revisionOf(dir) });
  Object.assign(attempt, { state: 'finished', evidence: candidate, report });
  writeRecord(file, record);
  return { ...report, attempts: record.attempts.map(({ state, revision }) => ({ state, revision })) };
}
