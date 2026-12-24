import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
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

/** The shipped study with only these alternatives, and without what refers to the others. */
const comparing = (alternatives, more = {}) => ({ ask: 'inspiration', alternatives, experiments: [], unexpected: [], recommendation: undefined, choice: undefined, ...more });

test('a copy is found through a rounding difference, on the other input only, and beside the original', async () => {
  const { file, dir } = studyWith(comparing([
    shipped.alternatives[0],
    { id: 'rounded', approach: 'A copy.', dir: 'artifacts/rounded' },
    { id: 'as-is', approach: 'As it is now.', dir: shipped.original },
    { id: 'other-half', approach: 'Slower after pushing on.', dir: 'artifacts/other-half' },
  ]));
  for (const [name, factor] of [['rounded', '1.0000000000001'], ['other-half', "(event.t === 400 && event.dy > 0 ? 0.5 : 1)"]]) {
    cpSync(artifact('follow'), join(dir, 'artifacts', name), { recursive: true });
    const source = join(dir, 'artifacts', name, 'artifact.mjs');
    writeFileSync(source, `${readFileSync(source, 'utf8').replace('export function create(', 'function follow(')}
export function create(...args) {
  const drawer = follow(...args);
  return { send: (event) => drawer.send(event.type === 'move' ? { ...event, dy: event.dy * ${factor} } : event), observe: () => drawer.observe() };
}
`);
  }
  const report = await checkStudy(file);
  assert.deepEqual(report.alternatives.map(({ id, sameAs }) => [id, sameAs]),
    [['follow', undefined], ['rounded', 'follow'], ['as-is', 'original'], ['other-half', undefined]]);
});

test('two different pictures can end a request for inspiration, and each has to exist', async () => {
  const picture = (id) => ({ id, approach: `Picture ${id}.`, dir: `artifacts/${id}`, picture: 'drawer.svg' });
  const { file, dir } = studyWith(comparing([picture('still'), picture('other')]));
  await assert.rejects(checkStudy(file), /"other" has no drawer.svg/);
  mkdirSync(join(dir, 'artifacts/other'));
  writeFileSync(join(dir, 'artifacts/other/drawer.svg'), '<svg xmlns="http://www.w3.org/2000/svg"/>');
  const report = await checkStudy(file);
  assert.deepEqual([report.ends, report.missing], ['labelled studies', []]);
  const twice = await check(comparing([picture('still'), { ...picture('still'), id: 'again' }]));
  assert.deepEqual([twice.alternatives[1].sameAs, twice.ends], ['still', 'not finished']);

  // A copy that works stays a copy when it also names a picture.
  const copied = studyWith(comparing([shipped.alternatives[0], picture('copy')]));
  cpSync(artifact('follow'), join(copied.dir, 'artifacts/copy'), { recursive: true });
  writeFileSync(join(copied.dir, 'artifacts/copy/drawer.svg'), '<svg xmlns="http://www.w3.org/2000/svg"/>');
  assert.equal((await checkStudy(copied.file)).alternatives[1].sameAs, shipped.alternatives[0].id);

  // So does one without a picture that follows a working version with one.
  const plain = studyWith(comparing([picture('first'), { id: 'plain', approach: 'A copy.', dir: 'artifacts/plain' }]));
  for (const id of ['first', 'plain']) cpSync(artifact('follow'), join(plain.dir, 'artifacts', id), { recursive: true });
  writeFileSync(join(plain.dir, 'artifacts/first/drawer.svg'), '<svg xmlns="http://www.w3.org/2000/svg"/>');
  assert.equal((await checkStudy(plain.file)).alternatives[1].sameAs, 'first');

  // Two pictures beside artifacts that stand still are two pictures.
  const mockups = studyWith(comparing([picture('left'), picture('right')]));
  for (const id of ['left', 'right']) {
    mkdirSync(join(mockups.dir, 'artifacts', id));
    writeFileSync(join(mockups.dir, 'artifacts', id, 'artifact.mjs'), 'export const create = () => ({ send() {}, observe: () => ({ open: 0 }) });');
    writeFileSync(join(mockups.dir, 'artifacts', id, 'drawer.svg'), `<svg xmlns="http://www.w3.org/2000/svg" id="${id}"/>`);
  }
  assert.deepEqual((await checkStudy(mockups.file)).missing, []);

  // The same recording played by two versions without a picture is one approach.
  const clip = { id: 'clip', approach: 'A film.', dir: 'artifacts/clip' };
  const played = studyWith(comparing([clip, { ...clip, id: 'again', dir: 'artifacts/again' }]));
  cpSync(artifact('clip'), join(played.dir, 'artifacts/again'), { recursive: true });
  assert.equal((await checkStudy(played.file)).alternatives[1].sameAs, 'clip');

  // The same recording once shown as a picture and once played, in either order.
  for (const swap of [false, true]) {
    const pair = [{ ...picture('shown'), picture: 'drawer.svg' }, clip];
    const both = studyWith(comparing(swap ? pair.reverse() : pair));
    cpSync(artifact('clip'), join(both.dir, 'artifacts/shown'), { recursive: true });
    writeFileSync(join(both.dir, 'artifacts/shown/drawer.svg'), '<svg xmlns="http://www.w3.org/2000/svg"/>');
    assert.deepEqual((await checkStudy(both.file)).missing, [], `swapped: ${swap}`);
  }
  await assert.rejects(check(comparing([{ ...picture('still'), picture: undefined }])), /"still" has no artifact.mjs, and names no picture/);
});

test('an open question needs two approaches, and a picture is none for a result', async () => {
  const few = /at least two approaches/;
  assert.match((await check(comparing([shipped.alternatives[0]]))).missing.join(), few);
  const still = { id: 'still', approach: 'A picture.', dir: 'artifacts/still', picture: 'drawer.svg' };
  assert.match((await check(comparing([shipped.alternatives[0], still], { ask: 'result' }))).missing.join(), few);
});

test('a study that could not be compared or attributed is refused', async () => {
  const [first, second] = shipped.interaction.instead;
  await assert.rejects(check({ interaction: { ...shipped.interaction, instead: [first, { ...second, t: 550 }] } }), /same moments/);
  await assert.rejects(check({ interaction: { ...shipped.interaction, becomes: undefined } }), /"higher" or "lower"/);
  await assert.rejects(check({ choice: { ...shipped.choice, words: '' } }), /exact words/);
  const tried = { choice: { ...shipped.choice, by: 'Ash Merrow' } };
  await assert.rejects(check(tried), /"Ash Merrow" chose, but gave no instruction/);
  assert.equal((await check({ ...tried, triedBy: ['Ash Merrow'] })).ends, 'usable result');
  await assert.rejects(check({ ...tried, triedBy: 'Ash Merrow' }), /triedBy is a list of names/);
  await assert.rejects(check({ recommendation: undefined, choice: { ...shipped.choice, by: 'agent' } }), /"agent" chose, but gave no instruction/);
});

test('a chosen version that fails the corrected conditions does not end the study', async () => {
  const { missing } = await check({ choice: { ...shipped.choice, set: {} } });
  assert.match(missing[0], /the chosen version fails: all-out/);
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
      { id: 'still', approach: 'A picture of the drawer.', dir: 'artifacts/still', picture: 'drawer.svg' }],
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

test('a recording that breaks on another input does not answer the hand', () => {
  const dir = mkdtempSync(join(temp, 'recording-'));
  const { asPlayed } = attempt('follow').answers.paths;
  writeFileSync(join(dir, 'artifact.mjs'), `const HAND = ${JSON.stringify(shipped.action.events.map(({ dy }) => dy ?? 0))};
const OPEN = ${JSON.stringify(asPlayed.slice(1))};
export function create({ labels }) {
  const state = { open: 0, labels };
  let i = 0;
  return { send({ dy = 0 }) { state.open = dy === HAND[i] ? OPEN[i] : NaN; i += 1; }, observe: () => state };
}
`);
  const recording = tryOut(record, shipped.interaction, dir);
  assert.deepEqual(recording.answers.paths.asPlayed, asPlayed);
  assert.deepEqual([recording.answers.reason, recording.works], ['missing-observation', false]);
});

test('a recording that stands still or jumps back on another input does not answer the hand', () => {
  const { asPlayed } = attempt('follow').answers.paths;
  // The last one drifts by a rounding error, which is no movement.
  for (const otherwise of ['', 'else state.open = 0;', 'else state.open += 1e-10;']) {
    const dir = mkdtempSync(join(temp, 'click-through-'));
    writeFileSync(join(dir, 'artifact.mjs'), `const HAND = ${JSON.stringify(shipped.action.events.map(({ dy }) => dy ?? 0))};
const OPEN = ${JSON.stringify(asPlayed.slice(1))};
export function create({ labels }) {
  const state = { open: 0, labels };
  let i = 0;
  return { send({ dy = 0 }) { if (dy === HAND[i]) { state.open = OPEN[i]; i += 1; } ${otherwise} }, observe: () => state };
}
`);
    const recording = tryOut(record, shipped.interaction, dir);
    assert.deepEqual(recording.answers.paths.asPlayed, asPlayed);
    assert.deepEqual([recording.answers.reason, recording.works], ['does-not-follow', false], otherwise);
    if (!otherwise) assert.equal(tryOut(record, { ...shipped.interaction, becomes: 'lower' }, dir).answers.reason, 'does-not-follow');
  }
  assert.equal(tryOut(record, { ...shipped.interaction, becomes: 'lower' }, artifact('follow')).answers.reason, 'does-not-follow');
});

test('an approach that does not load or shows nothing is no labelled study', async () => {
  for (const source of ['export function create() {', 'export const create = () => ({ send() {}, observe: () => ({}) });']) {
    const { file, dir } = studyWith(comparing(['a', 'b'].map((id) => ({ id, approach: id, dir: `artifacts/${id}` }))));
    for (const id of ['a', 'b']) {
      mkdirSync(join(dir, 'artifacts', id));
      writeFileSync(join(dir, 'artifacts', id, 'artifact.mjs'), source);
    }
    const { ends, missing } = await checkStudy(file);
    assert.equal(ends, 'not finished');
    assert.match(missing.join('; '), /"a" could not be compared: .+; "b" could not be compared: ./);
  }
});

test('only a watched number can go higher or lower', () => {
  const dir = join(mkdtempSync(join(temp, 'view-')), 'follow');
  cpSync(artifact('follow'), dir, { recursive: true });
  edit(join(dir, 'artifact.mjs'), 'observe: () => state', 'observe: () => ({ ...state, view: { open: state.open } })');
  for (const becomes of ['higher', 'lower']) {
    assert.equal(tryOut(record, { ...shipped.interaction, watch: 'view', becomes }, dir).answers.reason, 'missing-observation');
  }
});

test('an artifact that breaks only when it is run again could not be compared', () => {
  const dir = join(mkdtempSync(join(temp, 'third-')), 'follow');
  cpSync(artifact('follow'), dir, { recursive: true });
  edit(join(dir, 'artifact.mjs'), 'export { controls };', `import { appendFileSync, readFileSync } from 'node:fs';
export { controls };
const runs = new URL('./runs', import.meta.url);
appendFileSync(runs, '.');
if (readFileSync(runs).length === 3) throw new Error('worn out');`);
  const { answers } = tryOut(record, shipped.interaction, dir);
  assert.equal(answers.reason, 'missing-observation');
  assert.match(answers.detail, /worn out/);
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
  assert.deepEqual(failed.missing, []);
});

test('a check that broke or showed nothing is no check', async () => {
  const [entry] = shipped.leftOut;
  const broken = {
    'a syntax error': (probe) => writeFileSync(probe, 'export function create() {'),
    'a missing import': (probe) => writeFileSync(probe, "import './gone.mjs';"),
    'no artifact': (probe) => rmSync(probe),
    'nothing to judge': (probe) => edit(probe, 'observe: () => state', 'observe: () => ({})'),
  };
  for (const [name, spoil] of Object.entries(broken)) {
    const { file, dir } = studyWith({ leftOut: [{ ...entry, reason: undefined }] });
    spoil(join(dir, 'probes/throw/artifact.mjs'));
    const report = await checkStudy(file);
    assert.deepEqual([report.leftOut[0].check.verdict, report.ends], ['untried', 'not finished'], name);
    assert.match(report.missing[0], /called impossible, but its check did not run: ./, name);
  }

  // It breaks only after everything it had to show.
  const action = { ...entry.probe.action, events: [...entry.probe.action.events, { t: 300, type: 'frame' }] };
  const { file, dir } = studyWith({ leftOut: [{ ...entry, probe: { ...entry.probe, action } }] });
  edit(join(dir, 'probes/throw/artifact.mjs'), 'const passed = t - now;', "if (t === 300) throw new Error('late');\n      const passed = t - now;");
  const [{ check: late }] = (await checkStudy(file)).leftOut;
  assert.deepEqual([late.verdict, late.error], ['untried', 'Error: late']);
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

test('what one artifact does to its input or its starting data reaches no other artifact and no replay', () => {
  const greedy = {
    id: 'greedy',
    create: (start) => {
      start.labels.pop();
      const state = { open: 0, labels: start.labels };
      return { send(event) { assert.equal('mark' in event, false); event.dy *= 0.5; state.open += event.dy || 0; }, observe: () => state };
    },
  };
  const alone = session([{ id: 'follow', ...follow }], START);
  const beside = session([greedy, { id: 'follow', ...follow }], START);
  for (const trial of [alone, beside]) for (const event of structuredClone(shipped.action.events)) trial.send(event);
  assert.equal(openAt(alone.trace('follow'), 300), 120);
  assert.deepEqual(beside.trace('follow'), alone.trace('follow'));
  const first = beside.trace('greedy');
  beside.reset('greedy');
  beside.tune('follow', 'reach', 1);
  assert.deepEqual([beside.trace('greedy'), beside.trace('follow')], [first, alone.trace('follow')]);
});

test('a trial does not write through a linked control file', () => {
  const dir = join(mkdtempSync(join(temp, 'linked-')), 'notches');
  cpSync(artifact('notches'), dir, { recursive: true });
  const shared = join(dir, '..', 'shared.json');
  cpSync(join(dir, 'controls.json'), shared);
  rmSync(join(dir, 'controls.json'));
  symlinkSync('../shared.json', join(dir, 'controls.json'));
  const before = readFileSync(shared, 'utf8');
  symlinkSync(dir, join(dir, '..', 'by-link'));
  assert.equal(tryOut(record, shipped.interaction, join(dir, '..', 'by-link'), { notch: 80 }).answers.verdict, 'met');
  tryOut(record, shipped.interaction, dir, { notch: 80 });
  keep(dir, { notch: 80 }, join(dir, '..', 'kept'));
  assert.equal(readFileSync(shared, 'utf8'), before);
  assert.equal(JSON.parse(readFileSync(join(dir, '..', 'kept', 'controls.json'), 'utf8')).notch.value, 80);
});

test('a refused or failed keep leaves no folder behind', () => {
  const dir = join(mkdtempSync(join(temp, 'keep-')), 'notches');
  cpSync(artifact('notches'), dir, { recursive: true });
  const kept = join(dir, '..', 'kept');
  assert.throws(() => keep(dir, { notch: 999 }, kept), RangeError);
  assert.equal(existsSync(kept), false);
  assert.throws(() => keep(dir, {}, join(dir, 'inside')));
  assert.equal(existsSync(join(dir, 'inside')), false);
  // Relative paths, as in the README. A process of its own, because the fault this guards against aborts Node.
  const inside = spawnSync(process.execPath, [fileURLToPath(new URL('./cli.mjs', import.meta.url)), 'keep', 'notches', 'notches/inside'], { cwd: join(dir, '..'), encoding: 'utf8' });
  assert.equal(inside.status, 2, inside.stderr);
  assert.equal(existsSync(join(dir, 'inside')), false);
  keep(dir, { notch: 80 }, kept);

  // A link followed by `..`: the new folder has to be the one that is written to.
  const root = join(dir, '..');
  mkdirSync(join(root, 'shelf/deep'), { recursive: true });
  symlinkSync('shelf/deep', join(root, 'link'));
  mkdirSync(join(root, 'mine'));
  writeFileSync(join(root, 'mine/artifact.mjs'), '// my own work');
  assert.throws(() => keep(dir, {}, `${root}/link/../mine`), /EEXIST/);
  assert.deepEqual(readdirSync(join(root, 'mine')), ['artifact.mjs']);
  assert.equal(readFileSync(join(root, 'mine/artifact.mjs'), 'utf8'), '// my own work');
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
