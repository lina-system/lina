// The correction record: one JSON file that a fresh process can continue from.
import { randomUUID } from 'node:crypto';
import { closeSync, existsSync, lstatSync, openSync, readFileSync, realpathSync, renameSync, rmSync, truncateSync, writeFileSync } from 'node:fs';
import { capture, revisionOf } from '../shared/runner.mjs';
import { judge, MEASURES } from './judge.mjs';

function check(ok, problem) {
  if (!ok) throw new Error(`invalid correction: ${problem}`);
}

function validate(record) {
  const { action, corrections, choices, assumptions } = record;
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
      check(what.as !== 'trace' && to?.measure?.as !== 'trace', `${id} compares a trace, which has no size`);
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
  for (const { about } of assumptions) check(choices.some(({ id }) => id === about), `an assumption is about the unknown choice "${about}"`);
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

/** A later correction replaces the choices it names by id, adds those with a new id, and leaves every other one as it was. */
export function supersede(record, { by, instruction, choices, assumptions = [], preferences = [] }) {
  const correction = record.corrections.length;
  const next = new Map(choices.map((choice) => [choice.id, { ...choice, correction }]));
  check(next.size === choices.length, 'two choices share an id');
  const known = new Set(record.choices.map(({ id }) => id));
  return validate({
    ...record,
    corrections: [...record.corrections, { by, instruction }],
    choices: [...record.choices.map((choice) => next.get(choice.id) ?? choice), ...[...next.values()].filter(({ id }) => !known.has(id))],
    superseded: [...record.superseded, ...record.choices.filter(({ id }) => next.has(id))
      .map((choice) => ({ ...choice, supersededBy: correction }))],
    // An assumption about a replaced choice was a reading of words that no longer hold.
    assumptions: [...record.assumptions.filter(({ about }) => !next.has(about)), ...assumptions],
    preferences: [...record.preferences, ...preferences],
  });
}

export const readRecord = (file) => validate(JSON.parse(readFileSync(file, 'utf8')));

/** Creating <file>.next is the lock. */
function lock(file) {
  const next = `${file}.next`;
  try {
    return { next, handle: openSync(next, 'wx') };
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
    throw new Error(`another command is writing this record; if none is running, delete ${next}`);
  }
}

/** Takes a record away under its lock, so a command that is still writing it cannot bring it back. */
export function discard(file) {
  const { next, handle } = lock(file);
  try {
    closeSync(handle);
    rmSync(file, { force: true });
  } finally {
    rmSync(next, { force: true });
  }
}

/**
 * Renaming <file>.next into place both publishes the record and unlocks it.
 * A process that stops here leaves the previous record whole. When `make` or the saving fails, `undo` gets the error
 * while the file is still locked.
 */
export function replace(file, make, undo = () => {}) {
  const { next, handle } = lock(file);
  try {
    const record = make();
    writeFileSync(handle, `${JSON.stringify(record, null, 2)}\n`);
    closeSync(handle);
    renameSync(next, file);
    return record;
  } catch (error) {
    // Each step runs even if the one before it failed, and the first error stays the one that is thrown.
    const also = (step, failed) => {
      try {
        step();
      } catch (failure) {
        error.message += `; ${failed}: ${failure.message}`;
      }
    };
    // On a full disk `undo` needs the room that the unfinished record takes.
    also(() => { if (existsSync(next)) truncateSync(next); }, `${next} was not emptied`);
    also(() => undo(error), 'not undone');
    also(() => rmSync(next, { force: true }), `${next} is left`);
    throw error;
  }
}

/** Starts a record. The check needs the lock: another command may have started one while the baseline was replayed. */
export const writeRecord = (file, record) => replace(file, () => {
  // Not existsSync: a link to a record that is not there yet would be replaced.
  if (lstatSync(file, { throwIfNoEntry: false })) throw new Error(`${file} already holds a record or a link`);
  return record;
});

/**
 * `change` gets the record as it is now, so an update never brings back an older copy.
 * A link is followed first, because renaming over it would leave the real record behind.
 */
export const updateRecord = (file, change) => replace(realpathSync(file), () => change(readRecord(file)));

/**
 * Replays the action on the artifact as it is now and saves the result. A saved report is history:
 * whether the correction is applied comes only from the replay this call runs. A correction that arrives
 * during the replay is kept, and the replay is judged against it. Another record may have taken this one's place by
 * then, so the result is saved only where the attempt it belongs to is found.
 */
export function resume(file, dir) {
  const id = randomUUID();
  const isThis = (attempt) => attempt.id === id;
  const gone = `${file} was deleted or replaced during the replay, so the result was not saved`;
  const started = updateRecord(file, (record) => ({
    ...record,
    attempts: [
      ...record.attempts.map((earlier) => (earlier.state === 'started' ? { ...earlier, state: 'stopped' } : earlier)),
      { id, state: 'started', revision: revisionOf(dir) },
    ],
  }));
  const candidate = capture(dir, started.action);
  if (!existsSync(file)) throw new Error(gone);
  const { attempts } = updateRecord(file, (record) => {
    const index = record.attempts.findIndex(isThis);
    if (index < 0) throw new Error(gone);
    const report = judge(record, { candidate, revision: revisionOf(dir) });
    const finished = { id, state: 'finished', revision: candidate.revision, evidence: candidate, report };
    return { ...record, attempts: record.attempts.with(index, finished) };
  });
  const { report } = attempts.find(isThis);
  return { ...report, attempts: attempts.map(({ state, revision }) => ({ state, revision })) };
}
