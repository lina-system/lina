// The account of one design experiment: a correction record (../correction/record.mjs) with an `experiment` field.
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { createRecord, readRecord, supersede, updateRecord, writeRecord } from '../correction/record.mjs';
import { judge } from '../correction/judge.mjs';
import { capture, digest, revisionOf } from '../shared/runner.mjs';
import { linkTo, stateOf } from './links.mjs';
import { against, assess, standing } from './standing.mjs';

export function check(ok, problem) {
  if (!ok) throw new Error(problem);
}

const fileOf = (project) => join(project, 'account.json');
export const readAccount = (project) => readRecord(fileOf(project));
/** `edit` gets the account as it is now, and changes it or returns the next one. */
export const updateAccount = (project, edit) => updateRecord(fileOf(project), (record) => edit(record) ?? record);

function author({ experiment }, { by, says }, role) {
  const who = experiment.people.find(({ name }) => name === by);
  check(who, `"${by}" is not one of the people or agents in this account`);
  check(!role || who.role === role, `this needs a${role === 'agent' ? 'n agent' : ' person'}, and ${by} is not one`);
  check(says, `${by} said nothing`);
  return { by, role: who.role, says };
}

function checkTask({ choices, experiment }) {
  const task = choices.find(({ id }) => id === experiment.task.choice);
  check(task?.kind === 'outcome' && task.effect.every(({ becomes }) => typeof becomes.value === 'object'),
    'the recurring task must be an outcome choice that lists how every row should end');
}

export function start(project, request) {
  check(!existsSync(fileOf(project)), 'this project already has an account; open it instead');
  const { baseline, recording, sources, people, direction, outcome, task, proxies, stop, premises, decision } = request;
  check(stop?.plateau > 0 && stop.attempts > 0, 'set the stop condition before the first attempt');
  const action = JSON.parse(readFileSync(join(project, linkTo(project, recording).path), 'utf8'));
  const version = { id: baseline.id, ...linkTo(project, baseline.path) };
  const record = createRecord({ ...request, action }, join(project, baseline.path));
  record.experiment = {
    people, outcome, task, proxies, stop, premises,
    links: sources.map(({ id, what, path }) => ({ id, what, ...linkTo(project, path) })),
    versions: [version], decisions: [], judgements: [], questions: [], effects: [],
  };
  record.experiment.direction = author(record, direction, 'person');
  record.experiment.decisions.push({ ...author(record, decision), chooses: baseline.id, after: 0 });
  checkTask(record);
  writeRecord(fileOf(project), record);
}

/** The version the latest choosing decision names, and that decision. */
export function chosen({ experiment: { decisions, versions } }) {
  const decision = decisions.findLast(({ chooses }) => chooses);
  return { decision, version: versions.find(({ id }) => id === decision.chooses) };
}

/** Replays the chosen version as it is on disk now. `blockers` say why it cannot be trusted as a starting point. */
export function replayChosen(project, record) {
  const { version } = chosen(record);
  const state = stateOf(project, version);
  if (state !== 'current') return { blockers: [`the chosen version "${version.id}" is ${state}: ${version.path}`] };
  const replay = capture(join(project, version.path), record.action);
  if (replay.revision !== version.revision) return { blockers: ['the chosen version changed while it was replayed'] };
  const now = assess(record, replay);
  const saved = standing(record).rows.find((row) => row.version === version.id);
  const same = digest([now.wrong, now.proxies, now.unmet]) === digest([saved.wrong, saved.proxies, saved.unmet]);
  return { ...now, blockers: same ? [] : [`the chosen version "${version.id}" no longer gives its recorded result`] };
}

export function stopChanged({ attempts, experiment }) {
  return attempts.some(({ stop }) => stop !== digest(experiment.stop));
}

/** What the account must say before new work. The chosen version is replayed by run(). */
function ready(record, premise) {
  const { experiment, attempts } = record;
  check(!experiment.end, 'this experiment has ended');
  check(!stopChanged(record), 'the stop condition was changed after an attempt');
  check(attempts.length < experiment.stop.attempts, 'no attempts are left');
  const last = attempts.at(-1);
  check(last?.state !== 'finished' || last.learned, 'write down what the last attempt taught first');
  const known = experiment.premises.find(({ id }) => id === premise);
  check(known, `there is no premise "${premise}"`);
  const dropped = experiment.decisions.find(({ drops }) => drops === premise);
  check(!dropped, `the premise "${premise}" was dropped: ${dropped?.says}`);
}

/**
 * Saved as started before the work and finished after it, so a process that dies leaves an unfinished attempt.
 * `begin` checks the account and returns the attempt. `work` replays, and returns how to read the replay against the
 * account as it is afterwards, because a correction may have arrived. Nothing is replayed while the account is locked:
 * a process that dies there would keep everyone else out.
 */
function run(project, begin, work) {
  const before = readAccount(project);
  const { blockers } = replayChosen(project, before);
  check(blockers.length === 0, blockers.join('; '));
  const started = updateAccount(project, (record) => {
    check(isDeepStrictEqual(chosen(record).version, chosen(before).version), 'another version was chosen meanwhile; run this again');
    check(stateOf(project, chosen(record).version) === 'current', 'the chosen version changed while it was replayed');
    const attempt = begin(record);
    for (const earlier of record.attempts) if (earlier.state === 'started') earlier.state = 'stopped';
    const { best } = standing(record);
    const { id: version, revision } = record.experiment.versions.find(({ id }) => id === best.version);
    record.attempts.push({
      state: 'started', ...attempt, reference: { version, revision },
      inputs: digest(record.action), stop: digest(record.experiment.stop),
    });
  });
  const result = work(started);
  updateAccount(project, (record) => {
    const attempt = record.attempts[started.attempts.length - 1];
    check(attempt.state === 'started', 'another attempt started meanwhile, so this one was stopped');
    Object.assign(attempt, result(record), { state: 'finished' });
  });
}

function plan(record, { hypothesis, changed, expected, by }) {
  check(hypothesis && changed && expected?.says, 'an attempt needs its hypothesis, what changes and the expected result');
  return { by: author(record, { by, says: hypothesis }).by, hypothesis, changed, expected };
}

const CHANGED = 'the version changed while it was replayed, so this attempt was stopped';

export function tryVersion(project, input) {
  const { version: id, path, premise } = input;
  run(project, (record) => {
    const planned = plan(record, input);
    check(Number.isInteger(input.expected.wrong), 'say how many rows of the recurring task should end wrong');
    ready(record, premise);
    const { state, plateaus, best, rows } = standing(record);
    const { versions, decisions } = record.experiment;
    check(state !== 'reached' || decisions.some(({ continues, corrections, after }) =>
      continues && corrections === record.corrections.length && after > (best.attempt ?? -1)),
      'the outcome is reached: ask the person whether more work still helps them before polishing');
    check(!plateaus.includes(premise), `"${premise}" has stopped improving the task: test the premise or change the approach`);
    const link = linkTo(project, path);
    const repeat = [record.source, ...record.attempts].find((earlier) =>
      earlier.revision === link.revision && earlier.kind !== 'premise-test' && !['started', 'stopped'].includes(earlier.state));
    const rejected = decisions.find(({ rejects }) => rejects && rejects === repeat?.version);
    check(!repeat, `this exact version was already tried${rejected ? ` and rejected: ${rejected.says}` : ''}`);
    check(!rows.some(({ version }) => version === id), `the version name "${id}" is taken`);
    record.experiment.versions = [...versions.filter((version) => version.id !== id), { id, ...link }];
    return { kind: 'try', ...planned, premise, version: id, revision: link.revision };
  }, ({ action, attempts }) => {
    const dir = join(project, path);
    const evidence = capture(dir, action);
    const { revision } = attempts.at(-1);
    check(evidence.revision === revision && revisionOf(dir) === revision, CHANGED);
    return (record) => ({ evidence, report: judge(record, { candidate: evidence, revision }) });
  });
}

/** Varies one start value of a tried version. The premise fails when no value makes the recurring task come out right. */
export function testPremise(project, input) {
  const { premise, version: id, vary } = input;
  const versionOf = ({ experiment }) => experiment.versions.find((candidate) => candidate.id === id);
  run(project, (record) => {
    const planned = plan(record, input);
    ready(record, premise);
    const version = versionOf(record);
    check(version && stateOf(project, version) === 'current', `the version "${id}" is not available as it was tried`);
    check(vary?.values?.length > 0, 'a premise test needs the values to vary');
    return { kind: 'premise-test', ...planned, premise, version: id, revision: version.revision, vary };
  }, (started) => {
    const { action } = started;
    const tried = versionOf(started);
    const dir = join(project, tried.path);
    const replays = vary.values.map((value) =>
      ({ value, ...capture(dir, { ...action, start: { ...action.start, [vary.start]: value } }) }));
    check(replays.every(({ revision }) => revision === tried.revision) && stateOf(project, tried) === 'current', CHANGED);
    return (record) => {
      // Only the inputs differ, so the replay is read against the same expected rows.
      const cases = replays.map(({ value, steps, error, revision }) =>
        ({ value, wrong: assess(record, { kind: 'replay', steps, error, revision, action: digest(action) }).wrong ?? null }));
      return { cases, holds: cases.some(({ wrong }) => wrong?.length === 0) };
    };
  });
}

export const learn = (project, { next, ...input }) => updateAccount(project, (record) => {
  const last = record.attempts.at(-1);
  check(last?.state === 'finished', 'there is no finished attempt to learn from');
  check(!last.learned, 'the last attempt already has its lesson');
  last.learned = author(record, input);
  last.next = author(record, { by: input.by, says: next });
});

export const decide = (project, { chooses, rejects, drops, continues, ...input }) => updateAccount(project, (record) => {
  const { attempts } = record;
  const { rows, best } = standing(record);
  const row = (id) => rows.find(({ version }) => version === id);
  const said = author(record, input, continues ? 'person' : undefined);
  check([chooses, rejects, drops, continues].filter(Boolean).length === 1, 'a decision chooses, rejects, drops or continues one thing');
  for (const id of [chooses, rejects]) check(!id || row(id), `"${id}" has no finished attempt`);
  check(!drops || record.experiment.premises.some(({ id }) => id === drops), `there is no premise "${drops}"`);
  check(!chooses || said.role === 'person' || !['worse', 'not-measured'].includes(against(record, row(chooses), best).outcome),
    `"${chooses}" does worse on the recurring task than "${best.version}"; only a person can choose it`);
  // An attempt that is still running has shown nothing yet, so nobody could have decided about it.
  const after = attempts.length - (attempts.at(-1)?.state === 'started' ? 1 : 0);
  record.experiment.decisions.push({ ...said, chooses, rejects, drops, continues, corrections: record.corrections.length, after });
});

export const correct = (project, later) => updateAccount(project, (record) => {
  author(record, { by: later.by, says: later.instruction }, 'person');
  const next = supersede(record, later);
  checkTask(next);
  return next;
});

export const propose = (project, { id, ...input }) => updateAccount(project, (record) => {
  const { premises } = record.experiment;
  check(id && !premises.some((premise) => premise.id === id), `a new premise needs its own name, not "${id}"`);
  premises.push({ id, ...author(record, input) });
});

/** A person's taste and an agent's opinion are kept in different lists, and neither is read by standing(). */
export const prefer = (project, { about, ...input }) => updateAccount(project, (record) => {
  const { by, says } = author(record, input, 'person');
  record.preferences.push({ by, says, about });
});
export const opine = (project, { about, ...input }) => updateAccount(project, (record) => {
  record.experiment.judgements.push({ ...author(record, input, 'agent'), about });
});

export const ask = (project, input) => updateAccount(project, (record) => {
  record.experiment.questions.push(author(record, input));
});

const REASONS = ['budget', 'access', 'no-useful-attempt'];
/** Ends the work. What was reached is worked out by standing(), so an ending cannot claim it. */
export const end = (project, { because, ...input }) => updateAccount(project, (record) => {
  check(REASONS.includes(because), `an ending is because of ${REASONS.join(', ')}`);
  record.experiment.end = { ...author(record, input), because };
});
