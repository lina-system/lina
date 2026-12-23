import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createRecord, supersede } from '../correction/record.mjs';
import { runInOrder } from './order.mjs';
import { session } from './session.mjs';
import { checkStudy } from './study.mjs';
import { keep, tryOut } from './trial.mjs';
import * as follow from './artifacts/follow/artifact.mjs';
import * as notches from './artifacts/notches/artifact.mjs';

const here = fileURLToPath(new URL('.', import.meta.url));
const temp = mkdtempSync(join(tmpdir(), 'alternatives-'));
after(() => rmSync(temp, { recursive: true, force: true }));

const shipped = JSON.parse(readFileSync(join(here, 'seed-drawer.study.json'), 'utf8'));
const artifact = (name) => join(here, 'artifacts', name);

/** The shipped study with some fields replaced, beside its own copy of the artifacts. */
function studyWith(changes) {
  const dir = mkdtempSync(join(temp, 'study-'));
  for (const folder of ['artifacts', 'probes']) cpSync(join(here, folder), join(dir, folder), { recursive: true });
  const file = join(dir, 'study.json');
  writeFileSync(file, JSON.stringify({ ...shipped, ...changes }));
  return { file, dir };
}
const check = (changes) => checkStudy(studyWith(changes).file);

function edit(file, from, to) {
  const source = readFileSync(file, 'utf8');
  assert.equal(source.split(from).length, 2, `${file} has "${from}" once`);
  writeFileSync(file, source.replace(from, () => to));
}

const bytes = (dir) => Object.fromEntries(readdirSync(dir, { recursive: true, withFileTypes: true })
  .filter((entry) => entry.isFile())
  .map((entry) => join(entry.parentPath, entry.name))
  .map((file) => [file, readFileSync(file, 'base64')]));

const record = createRecord(shipped, artifact('toggle'));
const attempt = (name, values, on = record) => tryOut(on, shipped.interaction, artifact(name), values);
const unmet = ({ conditions }) => conditions.filter(({ verdict }) => verdict !== 'met').map(({ id }) => id);

test('the shipped study compares three approaches and ends with a usable result', () => {
  const result = spawnSync(process.execPath, [join(here, 'cli.mjs'), 'check', join(here, 'seed-drawer.study.json')], { cwd: temp, encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.equal(report.ends, 'usable result');
  assert.deepEqual(report.alternatives.map(({ id, label }) => [id, label]),
    [['follow', 'working study'], ['notches', 'working study'], ['lever', 'working study']]);
  assert.equal(new Set(report.alternatives.map(({ shown }) => JSON.stringify(shown))).size, 3);
  // The person's later correction holds for what was built before it and for the next attempt.
  assert.deepEqual(report.alternatives[0].problems, ['all-out: relation-not-met']);
  assert.equal(report.experiments.find(({ id }) => id === 'follow-reach').works, true);
  const turned = report.sameAction.find(({ id }) => id === 'turns-round');
  assert.deepEqual([turned.original, turned.chosen, turned.finished], ['unmet', 'met', 'met']);
});

test('the same approach in another colour is not another alternative', async () => {
  const { file, dir } = studyWith({
    alternatives: [shipped.alternatives[0], { id: 'red', approach: 'A red one.', dir: 'artifacts/red' }],
    experiments: [], unexpected: [], recommendation: undefined, choice: { ...shipped.choice, id: 'follow', set: { reach: 1.5 } },
  });
  cpSync(artifact('follow'), join(dir, 'artifacts/red'), { recursive: true });
  edit(join(dir, 'artifacts/red/artifact.mjs'), 'const LABEL_PX = 40;', "export const LOOK = 'red';\nconst LABEL_PX = 40;");
  const report = await checkStudy(file);
  assert.equal(report.alternatives[1].sameAs, 'follow');
  assert.equal(report.ends, 'not finished');
});

test('a settled direction skips the comparison and still needs a checked result', async () => {
  const settled = { choice: undefined, settled: shipped.choice };
  const report = await check(settled);
  assert.match(report.comparison, /^skipped/);
  assert.deepEqual([report.alternatives, report.experiments, report.ends], [[], [], 'usable result']);
  assert.equal((await check({ ...settled, finished: undefined })).ends, 'not finished');
});

test('inspiration can end with labelled studies, a requested result cannot', async () => {
  const changes = {
    alternatives: [...shipped.alternatives,
      { id: 'clip', approach: 'A film of the drawer.', dir: 'artifacts/clip' },
      { id: 'still', approach: 'A picture of the drawer.', dir: 'artifacts/still' }],
    choice: undefined, finished: undefined,
  };
  const studies = await check({ ...changes, ask: 'inspiration' });
  assert.equal(studies.ends, 'labelled studies');
  assert.deepEqual(studies.alternatives.filter(({ label }) => label !== 'working study').map(({ id }) => id), ['clip', 'still']);
  const result = await check({ ...changes, ask: 'result' });
  assert.deepEqual(result.missing, ['the person has not chosen', 'there is no finished artifact to use']);
});

test('a polished recording meets every condition and still fails the interaction check', () => {
  const clip = attempt('clip');
  assert.deepEqual(unmet(clip), []);
  assert.deepEqual([clip.answers.verdict, clip.answers.reason, clip.works], ['unmet', 'same-either-way', false]);
  assert.equal(attempt('still').answers.reason, 'missing-observation');
  for (const name of ['follow', 'notches', 'lever']) assert.equal(attempt(name).answers.verdict, 'met', name);
});

test('an artifact that moves by chance does not pass as answering the hand', () => {
  const dir = join(mkdtempSync(join(temp, 'chance-')), 'clip');
  cpSync(artifact('clip'), dir, { recursive: true });
  edit(join(dir, 'artifact.mjs'), 'state.open = at(', 'state.open = Math.random() + at(');
  assert.equal(tryOut(record, shipped.interaction, dir).answers.reason, 'not-repeatable');
});

test('nothing is called impossible without a small check', async () => {
  const [entry] = shipped.leftOut;
  const report = await check({ leftOut: [{ ...entry, probe: undefined }] });
  assert.equal(report.leftOut[0].check.verdict, 'untried');
  assert.deepEqual(report.missing, ['"throw" was called impossible without a check']);
  assert.deepEqual((await check({ leftOut: [{ ...entry, reason: undefined }] })).missing,
    ['"throw" was called impossible, but a small check works']);

  const { file, dir } = studyWith({});
  edit(join(dir, 'probes/throw/artifact.mjs'), 'state.open += speed * passed;', '');
  const failed = await checkStudy(file);
  assert.equal(failed.leftOut[0].check.verdict, 'this-check-did-not-work');
});

const START = shipped.action.start;
const openAt = (trace, t) => trace.findLast((step) => step.t <= t).state.open;

test('a control acts at once on the same input, resets, and takes its boundary values only', () => {
  const trial = session([{ id: 'follow', ...follow }, { id: 'notches', ...notches }], START);
  trial.load(shipped.action.events);
  const [before, other] = [trial.trace('follow'), trial.trace('notches')];
  assert.deepEqual([trial.values('follow'), openAt(before, 300)], [{ reach: 1 }, 120]);

  trial.tune('follow', 'reach', 2);
  assert.deepEqual([trial.values('follow'), openAt(trial.trace('follow'), 300)], [{ reach: 2 }, 240]);
  assert.deepEqual(trial.trace('notches'), other);
  trial.tune('follow', 'reach', 0.5);
  assert.equal(openAt(trial.trace('follow'), 300), 60);

  for (const outside of [2.25, 0.25, NaN]) assert.throws(() => trial.tune('follow', 'reach', outside), /reach goes from 0.5 to 2/);
  assert.deepEqual(trial.values('follow'), { reach: 0.5 });

  trial.reset('follow');
  assert.deepEqual([trial.values('follow'), trial.trace('follow')], [{ reach: 1 }, before]);
  for (const reach of [2, 1, 2]) trial.tune('follow', 'reach', reach);
  const again = trial.trace('follow');
  trial.load(shipped.action.events);
  assert.deepEqual(trial.trace('follow'), again);
  assert.deepEqual(session([{ id: 'follow', ...follow }], START).values('follow'), { reach: 1 });
});

test('input after a control was changed goes on from the replayed state', () => {
  const trial = session([{ id: 'follow', ...follow }], START);
  trial.send({ t: 0, type: 'down' });
  trial.send({ t: 16, type: 'move', dy: 40 });
  trial.tune('follow', 'reach', 2);
  trial.send({ t: 32, type: 'move', dy: 10 });
  assert.deepEqual(trial.trace('follow').map(({ state }) => state.open), [0, 0, 80, 100]);
});

test('trials leave the original byte-identical, even when the artifact saves its own setting', () => {
  const dir = join(mkdtempSync(join(temp, 'saves-')), 'follow');
  cpSync(artifact('follow'), dir, { recursive: true });
  edit(join(dir, 'artifact.mjs'), 'export { controls };', `import { writeFileSync } from 'node:fs';
export { controls };
writeFileSync(new URL('./.last-setting', import.meta.url), JSON.stringify(controls));`);
  const before = bytes(dir);
  const first = tryOut(record, shipped.interaction, dir);
  assert.equal(tryOut(record, shipped.interaction, dir, { reach: 2 }).answers.paths.asPlayed[4], 240);
  assert.deepEqual(tryOut(record, shipped.interaction, dir), first);
  assert.deepEqual(bytes(dir), before);

  const kept = join(dir, '..', 'kept');
  keep(dir, { reach: 2 }, kept);
  assert.equal(JSON.parse(readFileSync(join(kept, 'controls.json'), 'utf8')).reach.value, 2);
  assert.deepEqual(bytes(dir), before);
  assert.throws(() => keep(dir, { reach: 1 }, dir), /EEXIST/);
});

test('what the person says about the first slice changes what the next attempt has to do', () => {
  assert.equal(attempt('follow').works, true);
  const corrected = shipped.corrections.reduce(supersede, record);
  assert.deepEqual(unmet(attempt('follow', {}, corrected)), ['all-out']);
  assert.equal(attempt('follow', { reach: 1.5 }, corrected).works, true);
});

test('independent trials run together within the limit, a dependent one waits and builds on the earlier values', async () => {
  const started = [];
  const finish = new Map();
  let changed = Promise.withResolvers();
  const run = ({ id }) => new Promise((resolve) => {
    started.push(id);
    finish.set(id, () => resolve({}));
    changed.resolve();
  });
  async function untilStarted(count) {
    while (started.length < count) {
      await changed.promise;
      changed = Promise.withResolvers();
    }
  }
  const results = runInOrder([
    { id: 'stops', set: { notch: 80 } },
    { id: 'reach', after: 'stops', set: { reach: 1.5 } },
    { id: 'speed', set: { speed: 2 } },
    { id: 'colour' },
  ], run, 2);
  await untilStarted(2);
  assert.deepEqual(started, ['stops', 'speed']);
  finish.get('speed')();
  await untilStarted(3);
  assert.deepEqual(started, ['stops', 'speed', 'colour']);
  finish.get('colour')();
  finish.get('stops')();
  await untilStarted(4);
  assert.equal(started[3], 'reach');
  finish.get('reach')();
  assert.deepEqual((await results).get('reach').values, { notch: 80, reach: 1.5 });

  await assert.rejects(runInOrder([{ id: 'reach', after: 'stops' }, { id: 'stops' }], run, 2), /not listed before it/);
});

test('an unexpected result is carried forward only when it meets the original conditions', async () => {
  const report = await check({});
  assert.deepEqual(report.unexpected.map(({ id, carriedForward }) => [id, carriedForward]), [['two-labels', true], ['flies-out', false]]);
  assert.ok(report.unexpected[1].problems.includes('turns-round: swapped-outcome'));
});

test('a recommendation is never taken for the person\'s choice', async () => {
  const report = await check({});
  assert.deepEqual([report.recommendation.id, report.choice.id], ['follow', 'notches']);
  const waiting = await check({ choice: undefined });
  assert.deepEqual([waiting.choice, waiting.missing], [undefined, ['the person has not chosen']]);
  await assert.rejects(check({ choice: { ...shipped.choice, by: 'agent' } }), /not the person's choice/);
});

test('the action is run again on the finished artifact, not on an earlier report', async () => {
  const { file, dir } = studyWith({});
  assert.equal((await checkStudy(file)).ends, 'usable result');
  const finished = join(dir, 'artifacts/seed-box/artifact.mjs');
  const send = 'return drawer.send(event);';

  edit(finished, send, 'return event.dy < 0 ? undefined : drawer.send(event);');
  const stuck = await checkStudy(file);
  assert.equal(stuck.ends, 'not finished');
  assert.match(stuck.missing[0], /finished artifact fails: .*turns-round/);

  edit(finished, 'return event.dy < 0 ? undefined : drawer.send(event);', send);
  edit(join(dir, 'artifacts/seed-box/drawer/controls.json'), '"value": 80', '"value": 40');
  assert.deepEqual((await checkStudy(file)).missing, ['the finished artifact no longer moves like the chosen version']);
});

test('in the finished drawer only a packet whose label shows can be taken', async () => {
  const { create } = await import('./artifacts/seed-box/artifact.mjs');
  const box = create(START);
  for (const event of [{ t: 0, type: 'down' }, { t: 10, type: 'move', dy: 40 }]) box.send(event);
  for (const label of ['Basil', 'Lovage']) box.send({ t: 20, type: 'take', label });
  const { packets } = box.observe();
  assert.deepEqual([packets.Basil, packets.Lovage], [2, 3]);
});
