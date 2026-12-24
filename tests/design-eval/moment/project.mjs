// Models who may find a moment, in one JSON file per project. It is not the product's access control: whoever can
// read the file can read everything in it, and a session is believed about who it is.
import { existsSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { discard, replace, writeRecord } from '../correction/record.mjs';
import { digest } from '../shared/runner.mjs';
import { describe } from './moment.mjs';
import { actionsOf, documented, isTimed, permitted, restricted } from './recording.mjs';
import { correctionCase, reproduce } from './reproduce.mjs';

const need = (value, problem) => {
  if (!value) throw new Error(problem);
  return value;
};

/** Access is read from the project every time. A refusal does not say whether there was anything to find. */
function enter(file, session) {
  const project = JSON.parse(readFileSync(file, 'utf8'));
  need(session.project === project.id && project.access.includes(session.person), 'nothing found');
  return project;
}

function enterAsOwner(file, session) {
  const project = enter(file, session);
  need(session.person === project.owner, 'only the owner of the project can do this');
  return project;
}

/** Access is checked and the project changed under one lock, so no command works from an older copy. */
const update = (file, session, who, change, undo) => replace(realpathSync(file), () => {
  const project = who(file, session);
  return change(project) ?? project;
}, undo);

const momentOf = (project, id) => need(project.moments.find((moment) => moment.id === id), `there is no moment "${id}"`);
// A link is followed first, so a case is found again whichever name the project was opened by.
const caseFile = (file, id) => `${realpathSync(file)}.${id}.correction.json`;

export function start(file, { project, person }) {
  writeRecord(file, { id: project, owner: person, access: [person], recordings: [], moments: [] });
}

export function grant(file, session, person) {
  update(file, session, enterAsOwner, (project) => ({ ...project, access: [...new Set([...project.access, person])] }));
}

export function revoke(file, session, person) {
  update(file, session, enterAsOwner, (project) => {
    need(person !== project.owner, 'the owner keeps access');
    return { ...project, access: project.access.filter((other) => other !== person) };
  });
}

const isSpan = (span) => isTimed(span) && span.from <= span.to;

/** Only the permitted part of the documented fields is ever written down. `version` names that part, so it tells nothing about the rest. */
export function supply(file, session, recording) {
  update(file, session, enterAsOwner, (project) => {
    const { id, artifact, permission, frames, speech } = recording;
    need([id, artifact, permission.by, ...speech.flatMap((segment) => [segment.id, segment.speaker])].every((name) => typeof name === 'string'),
      'the recording, its artifact, whoever permitted it, each comment and each speaker need a name in plain text');
    need(permission.project === project.id, 'this recording is not permitted for this project');
    need([permission, ...permission.withheld].every(isSpan), 'a permission needs the times it covers, from start to end');
    need(frames.every(({ t }, i) => Number.isFinite(t) && (i === 0 || t > frames[i - 1].t)), 'every frame needs a time, later than the one before');
    need(speech.every((segment) => isSpan(segment) || (segment.from ?? segment.to ?? null) === null),
      'a comment has a start and an end in that order, or no time at all');
    need(!project.recordings.some((other) => other.id === id), `"${id}" is already here`);
    // A moment keeps the name of a removed recording, and would show the new one as its source.
    need(!project.moments.some((moment) => moment.recording === id), `"${id}" is the name of a recording that moments refer to; supply this one under another`);
    // These two names stay in a moment after the recording is removed.
    for (const name of [id, ...speech.map((segment) => segment.id)]) need(!quotes(name, recording), `the name "${name}" quotes the recording; choose another`);
    const kept = permitted(documented(recording));
    project.recordings.push({ ...kept, version: digest(kept) });
  });
}

/** Saves a comment and how somebody read it. Everything else about the moment stays in the recording. */
export function note(file, session, { id, recording: name, comment, reading }) {
  update(file, session, enter, (project) => {
    need(/^[a-z0-9-]+$/.test(id) && !project.moments.some((moment) => moment.id === id), `"${id}" is not a new, plain id`);
    const recording = need(project.recordings.find((other) => other.id === name), `there is no recording "${name}"`);
    need(!quotes(id, recording), 'the name of the moment quotes the recording; choose another');
    const segment = need(recording.speech.find((other) => other.id === comment), `there is no comment "${comment}"`);
    need(!reading || segment.text, 'words that were not heard cannot be read as good or bad');
    need(!reading || ['positive', 'negative'].includes(reading.judgement), 'a reading is positive or negative');
    need(!reading || !quotes(reading.says ?? '', recording), 'the reading quotes the recording; say it in your own words');
    project.moments.push({ id, recording: name, version: recording.version, comment,
      reading: reading && { by: session.person, judgement: reading.judgement, says: reading.says } });
  });
}

function view(project, moment) {
  const { id, recording: name, version, decision } = moment;
  const recording = project.recordings.find((other) => other.id === name);
  if (!recording) {
    return { id, source: { recording: name, version, available: false }, decision,
      open: [{ about: 'source', says: 'The recording is no longer available.' }] };
  }
  const { artifact, permission } = recording;
  return { id, source: { recording: name, version, available: true, artifact, permission }, decision, ...describe(recording, moment) };
}

export const list = (file, session) => enter(file, session).moments
  .map(({ id, recording, comment, decision }) => ({ id, recording, comment, decision }));

export function find(file, session, id) {
  const project = enter(file, session);
  return view(project, momentOf(project, id));
}

/**
 * Chinese and Japanese put no spaces between words, so a quote runs on into what follows it. A shorter run is often a
 * single name or an ordinary word.
 */
const UNSPACED = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ー]{8,}/gu;

const wordsOf = (text) => text.normalize('NFKC').toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];

const textsIn = (value) => (typeof value === 'string' ? [value]
  : value && typeof value === 'object' ? Object.entries(value).flat().flatMap(textsIn) : []);

/** Three words in a row, or all of a shorter comment. Short text in a frame is mostly names a decision has to use. */
function quotes(says, { start, frames, speech }) {
  const said = ` ${wordsOf(says).join(' ')} `;
  const holds = (words, size) => words.some((_, i) => i + size <= words.length && said.includes(` ${words.slice(i, i + size).join(' ')} `));
  return speech.some(({ text }) => { const words = wordsOf(text ?? ''); return holds(words, Math.min(3, words.length)); })
    || speech.some(({ text }) => ((text ?? '').normalize('NFKC').match(UNSPACED) ?? []).some((run) => says.normalize('NFKC').includes(run)))
    || textsIn([start, frames]).some((text) => holds(wordsOf(text), 3));
}

/**
 * A person says which action it was and what to do about it. No words in the recording can take this step. The decision
 * outlives the recording, so it may not quote it.
 */
export function decide(file, session, id, { action: name, says }) {
  update(file, session, enter, (project) => {
    const moment = momentOf(project, id);
    const recording = need(project.recordings.find((other) => other.id === moment.recording), 'the recording is no longer available');
    const action = need(actionsOf(recording).find((other) => other.id === name), `the recording shows no action "${name}"`);
    need(action.to !== undefined, `the end of "${name}" is not recorded`);
    need(says, 'a decision needs words');
    need(!quotes(says, recording), 'the decision quotes the recording; say it in your own words');
    moment.decision = { by: session.person, action: name, from: action.from, to: action.to, says };
    discard(caseFile(file, id));
  });
}

/**
 * Reproduces the decided action and, when that works, writes the correction case that ../correction can resume.
 * It holds the project for that time: a part withheld meanwhile would otherwise end up in the case.
 */
export function handOver(file, session, id, dir, request) {
  let result;
  update(file, session, enter, (project) => { result = buildCase(file, project, id, dir, request); }, (error) => {
    if (!result?.correction) return;
    try {
      rmSync(result.correction, { force: true });
    } catch (failure) {
      error.message += `; ${result.correction} is left: ${failure.message}`;
    }
  });
  return result;
}

function buildCase(file, project, id, dir, request) {
  const moment = momentOf(project, id);
  const { decision } = moment;
  need(decision, 'nobody has decided which action this is about');
  const recording = project.recordings.find((other) => other.id === moment.recording);
  if (!recording) return { reproduced: false, missing: { condition: 'source', detail: 'the recording is no longer available' } };
  const comment = recording.speech.find((segment) => segment.id === moment.comment);
  need(comment.text, 'there are no words to hand over');
  const result = reproduce(recording, decision, dir);
  if (!result.reproduced) return result;
  const reference = { project: project.id, id, recording: moment.recording, version: moment.version, decision };
  writeRecord(caseFile(file, id), correctionCase(recording, decision, comment, reference, dir, request));
  return { ...result, correction: caseFile(file, id) };
}

/** Runs `act` while it holds the lock of every file. `replace` unlocks a file and leaves it as it was when its callback throws. */
function holding([file, ...others], act) {
  if (!file) return act();
  // `replace` adds to this message what went wrong while it unlocked the file.
  const released = 'a case could not be released';
  const finished = new Error(released);
  try {
    replace(file, () => {
      holding(others, act);
      throw finished;
    });
  } catch (error) {
    if (error !== finished || error.message !== released) throw error;
  }
}

/**
 * Changes the project and deletes the cases made from one recording, which hold its events and words. Every case is held
 * before the first is deleted, and those already deleted are put back if the project cannot be saved. The project stays
 * locked until then, so no other command can withdraw the recording in between.
 */
function withdraw(file, session, name, change) {
  const deleted = new Map();
  update(file, session, enterAsOwner, (project) => {
    change(project);
    const cases = project.moments.filter(({ recording }) => recording === name).map(({ id }) => caseFile(file, id));
    holding(cases, () => {
      for (const path of cases.filter((path) => existsSync(path))) {
        const saved = readFileSync(path);
        rmSync(path);
        deleted.set(path, saved);
      }
    });
  }, (error) => {
    for (const [path, saved] of deleted) {
      try {
        writeFileSync(path, saved);
      } catch (failure) {
        error.message += `; ${path} is lost: ${failure.message}`;
      }
    }
  });
}

export function restrict(file, session, name, { from, to }) {
  const span = { from, to };
  withdraw(file, session, name, (project) => {
    const index = project.recordings.findIndex(({ id }) => id === name);
    need(index >= 0, `there is no recording "${name}"`);
    need(isSpan(span), 'a restriction needs a start and an end');
    const recording = restricted(project.recordings[index], span);
    project.recordings[index] = recording;
    const hidden = new Set(recording.speech.filter(({ withheld }) => withheld).map(({ id }) => id));
    for (const moment of project.moments) if (moment.recording === name && hidden.has(moment.comment)) delete moment.reading;
  });
}

/** Takes the recording away. The decision and its interval stay; the words, frames and reading do not. */
export function remove(file, session, name) {
  withdraw(file, session, name, (project) => {
    need(project.recordings.some(({ id }) => id === name), `there is no recording "${name}"`);
    project.recordings = project.recordings.filter(({ id }) => id !== name);
    for (const moment of project.moments) if (moment.recording === name) delete moment.reading;
  });
}
