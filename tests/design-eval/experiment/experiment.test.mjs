import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import fs, { chmodSync, cpSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  correct, decide, end, learn, opine, prefer, propose, readAccount, start, testPremise, tryVersion, updateAccount,
} from './account.mjs';
import { open } from './open.mjs';
import { checkAnswer, packet } from './packet.mjs';

const here = fileURLToPath(new URL('.', import.meta.url));
const temp = mkdtempSync(join(tmpdir(), 'design-experiment-'));
after(() => rmSync(temp, { recursive: true, force: true }));

const read = (...path) => readFileSync(join(...path), 'utf8');
const json = (...path) => JSON.parse(read(...path));
const example = join(here, 'stairwell');
const first = json(example, 'sessions/first.json');
const second = json(example, 'sessions/second.json');
const correction = json(example, 'sessions/correction.json');
const steps = { try: tryVersion, 'test-premise': testPremise, learn, decide, propose, prefer, opine, ask: () => {} };
const play = (project, session) => session.forEach(({ step, ...input }) => steps[step](project, input));
const upTo = (version) => first.slice(0, first.findIndex((step) => step.step === 'try' && step.version === version));
const step = (version) => {
  const { step: _, ...input } = [...first, ...second].find((entry) => entry.step === 'try' && entry.version === version);
  return input;
};

function copy(from) {
  const project = join(mkdtempSync(join(temp, 'p-')), 'stairwell');
  cpSync(from, project, { recursive: true });
  return project;
}

function fresh(change = {}) {
  const project = copy(example);
  start(project, { ...json(project, 'experiment.json'), ...change });
  return project;
}

let afterFirst;
let afterSecond;
before(() => {
  afterFirst = fresh();
  play(afterFirst, first);
  afterSecond = copy(afterFirst);
  correct(afterSecond, correction);
  play(afterSecond, second);
});

const cli = (...args) => spawnSync(process.execPath, [join(here, 'cli.mjs'), ...args], { cwd: temp, encoding: 'utf8' });

/** Counts what arrives. `reply` decides how each request ends. */
async function receiver(reply = (_, response) => response.end()) {
  const received = [];
  const server = createServer(async (request, response) => {
    received.push(JSON.parse((await request.toArray()).join('')));
    reply(request, response);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  after(() => server.close());
  return { received, url: `http://127.0.0.1:${server.address().port}/` };
}

// Asynchronous, because the receiver answers from this process.
async function tell(project, url, onSpawn = () => {}) {
  const message = join(project, '..', 'message.json');
  writeFileSync(message, JSON.stringify({ to: 'Odile Brandt', says: 'A new card is hanging in the stairwell.' }));
  const child = spawn(process.execPath, [join(here, 'cli.mjs'), 'tell', project, message, url]);
  onSpawn(child);
  let out = '';
  child.stdout.on('data', (text) => { out += text; });
  const [code, signal] = await once(child, 'close');
  return { code, signal, result: out && JSON.parse(out) };
}

test('one account names the direction, the versions, the authors, the rejections and the open questions', () => {
  const view = open(afterSecond);
  assert.equal(view.direction.by, 'Odile Brandt');
  assert.deepEqual(view.links.map(({ path, state }) => [path, state]),
    [['brief.md', 'current'], ['sources/visit-notes.md', 'current'], ['sources/wet-round.json', 'current']]);
  assert.equal(view.chosen.path, 'versions/lift-line');
  assert.equal(view.chosen.decision.by, 'Odile Brandt');
  assert.deepEqual(view.chosen.replay.wrong, []);
  assert.deepEqual(view.rejected.map(({ by, rejects, drops }) => [by, rejects ?? drops]),
    [['worker-1', 'sweep'], ['worker-1', 'drips-come-soon']]);
  assert.ok(view.versions.every(({ state }) => state === 'current'));
  assert.deepEqual(view.blockers, []);

  const saved = read(afterSecond, 'account.json');
  for (const original of ['brief.md', 'sources/visit-notes.md', 'versions/lift-line/artifact.mjs']) {
    for (const line of read(example, original).split('\n').filter((text) => text.length > 40)) {
      assert.ok(!saved.includes(line), `the account copied from ${original}: ${line}`);
    }
  }
});

test('a missing, changed, unreadable or outside original is visible, and the rest still opens', () => {
  const project = copy(afterSecond);
  const linked = (id) => open(project).links.find((link) => link.id === id).state;
  writeFileSync(join(project, 'brief.md'), 'Another brief.');
  rmSync(join(project, 'sources/visit-notes.md'));
  assert.equal(linked('brief'), 'changed');
  assert.equal(linked('visit'), 'missing');
  assert.deepEqual(open(project).blockers, []);

  chmodSync(join(project, 'brief.md'), 0o000);
  // Root reads every file, so there the same link is only changed.
  assert.equal(linked('brief'), process.getuid() === 0 ? 'changed' : 'no-access');

  const elsewhere = join(project, '..', 'private.md');
  writeFileSync(elsewhere, 'Not part of this project.');
  symlinkSync(elsewhere, join(project, 'sources/visit-notes.md'));
  assert.equal(linked('visit'), 'outside');
  const other = copy(example);
  assert.throws(() => start(other, { ...json(other, 'experiment.json'), sources: [{ id: 'x', what: 'x', path: '../private.md' }] }), /outside/);
});

test('nothing new starts while the chosen version is gone or changed', () => {
  const project = copy(afterFirst);
  const path = join(project, 'versions/lift-flash');
  renameSync(path, `${path}-away`);
  assert.equal(cli('open', project).status, 1);
  assert.throws(() => tryVersion(project, step('lift-line')), /"lift-flash" is missing/);
  renameSync(`${path}-away`, path);
  writeFileSync(join(path, 'artifact.mjs'), read(path, 'artifact.mjs').replace('FINGER_MS = 90', 'FINGER_MS = 10'));
  assert.throws(() => tryVersion(project, step('lift-line')), /"lift-flash" is changed/);
  assert.equal(readAccount(project).attempts.length, 6);
});

test('every attempt keeps what was expected, what happened and what it taught, including surprises', () => {
  const { attempts } = open(afterSecond);
  for (const attempt of attempts) {
    for (const field of ['hypothesis', 'changed', 'inputs', 'reference', 'expected', 'checks', 'learned', 'next']) {
      assert.ok(attempt[field], `${attempt.kind} ${attempt.version} has ${field}`);
    }
  }
  assert.equal(new Set(attempts.map(({ inputs }) => inputs)).size, 1);
  assert.deepEqual(attempts.filter(({ kind }) => kind === 'try').map(({ version, checks, reference, surprise }) =>
    [version, checks.wrong, reference.version, surprise]), [
    ['wait-600', ['fern'], 'as-used', true],
    ['sweep', ['cactus', 'aloe'], 'wait-600', true],
    ['wait-800', ['fern', 'cactus'], 'wait-600', true],
    ['wait-1000', ['cactus'], 'wait-600', true],
    ['lift-flash', [], 'wait-1000', false],
    ['lift-line', [], 'lift-flash', false],
  ]);

  const project = fresh();
  tryVersion(project, step('wait-600'));
  assert.throws(() => tryVersion(project, step('sweep')), /what the last attempt taught/);
});

test('a better proxy cannot hide a worse result on the recurring task', () => {
  const project = fresh();
  play(project, upTo('wait-800'));
  const sweep = open(project).attempts.find(({ version }) => version === 'sweep').checks.against;
  assert.deepEqual(sweep, {
    version: 'wait-600', outcome: 'worse', proxies: { finished: 'better', waiting: 'same' }, misleading: true,
  });
  assert.equal(open(project).standing.best.version, 'wait-600');
  assert.throws(() => decide(project, { by: 'worker-1', chooses: 'sweep', says: 'It finishes.' }), /does worse on the recurring task/);

  // A person may still prefer it. The measured best does not move.
  decide(project, { by: 'Odile Brandt', chooses: 'sweep', says: 'I like it.' });
  assert.equal(open(project).chosen.id, 'sweep');
  assert.equal(open(project).standing.best.version, 'wait-600');
});

test('measurements, the preference of a person and the opinion of an agent stay apart', () => {
  const project = copy(afterFirst);
  const { standing } = open(project);
  prefer(project, { by: 'Odile Brandt', about: 'sweep', says: 'Sweeping was more fun.' });
  opine(project, { by: 'worker-1', about: 'sweep', says: 'Sweeping looks best.' });
  const view = open(project);
  assert.deepEqual(view.standing, standing);
  assert.equal(view.preferences.at(-1).says, 'Sweeping was more fun.');
  assert.equal(view.judgements.at(-1).says, 'Sweeping looks best.');
  assert.throws(() => prefer(project, { by: 'worker-1', says: 'Nice.' }), /needs a person/);
  assert.throws(() => opine(project, { by: 'Odile Brandt', says: 'Nice.' }), /needs an agent/);
  assert.throws(() => correct(project, { ...correction, by: 'worker-1' }), /needs a person/);
});

test('a premise that stops helping must be tested or left', () => {
  const project = fresh();
  const stuck = first.findIndex(({ step: name }) => name === 'test-premise');
  play(project, first.slice(0, stuck));
  assert.equal(open(project).standing.state, 'plateau');
  const more = { ...step('lift-flash'), premise: 'drips-come-soon' };
  assert.throws(() => tryVersion(project, more), /test the premise or change the approach/);

  play(project, first.slice(stuck, stuck + 2));
  const { cases, holds } = open(project).attempts.at(-1).checks;
  assert.equal(holds, false);
  assert.equal(cases.length, 16);
  assert.ok(cases.every(({ wrong }) => wrong.length > 0));
  play(project, first.slice(stuck + 2, stuck + 3));
  assert.throws(() => tryVersion(project, more), /was dropped: A drip can come later/);

  play(project, first.slice(stuck + 3));
  assert.equal(open(project).standing.state, 'reached');
});

test('a rejected version is recognised under another name', () => {
  const project = copy(afterFirst);
  correct(project, correction);
  cpSync(join(project, 'versions/sweep'), join(project, 'versions/one-touch'), { recursive: true });
  const again = { ...step('sweep'), version: 'one-touch', path: 'versions/one-touch' };
  assert.throws(() => tryVersion(project, again), /already tried and rejected: It ticks plants nobody watered/);
});

test('a fresh process continues after a killed attempt, from the newest words, without repeating a message', async () => {
  const project = copy(afterFirst);
  const { received, url } = await receiver();
  assert.equal((await tell(project, url)).result.state, 'sent');
  const summary = join(project, 'summary.json');
  writeFileSync(summary, JSON.stringify({ asOf: open(project).asOf, says: 'Done. lift-flash is chosen and it flashes, as Odile asked.' }));
  correct(project, correction);

  // The version kills the process that replays it, in the middle of the round.
  const file = join(project, 'versions/lift-line/artifact.mjs');
  const working = readFileSync(file, 'utf8');
  writeFileSync(file, working.replace('state.waiting = false;', "process.kill(process.ppid, 'SIGKILL'); process.exit();"));
  const input = join(project, 'try.json');
  writeFileSync(input, JSON.stringify(step('lift-line')));
  assert.equal(cli('try', project, input).signal, 'SIGKILL');
  writeFileSync(file, working);

  const opened = cli('open', project, summary);
  assert.equal(opened.status, 0, opened.stderr);
  const view = JSON.parse(opened.stdout);
  assert.equal(view.summary.state, 'stale');
  assert.deepEqual(view.summary.missed.corrections.map(({ instruction }) => instruction), [correction.instruction]);
  assert.equal(view.choices.find(({ id }) => id === 'finish-signal').says, correction.choices[0].says);
  assert.ok(view.links.every(({ state }) => state === 'current'));
  // The chosen example was replayed now, and it no longer meets what Odile asks.
  assert.deepEqual(view.chosen.replay.wrong, []);
  assert.deepEqual(view.chosen.replay.unmet.map(({ id }) => id), ['finish-signal']);
  assert.equal(view.attempts.at(-1).state, 'stopped');
  assert.equal(view.attempts.at(-1).hypothesis, step('lift-line').hypothesis);
  assert.equal(view.standing.state, 'open');
  assert.throws(() => decide(project, { by: 'Odile Brandt', chooses: 'lift-line', says: 'Take it.' }), /no finished attempt/);

  const session = join(project, 'sessions/second.json');
  const next = cli('play', project, session);
  assert.equal(next.status, 0, next.stderr);
  assert.deepEqual(readAccount(project).attempts.slice(-2).map(({ state }) => state), ['stopped', 'finished']);
  assert.equal(open(project).standing.state, 'reached');

  assert.deepEqual((await tell(project, url)).result, { sent: false, state: 'sent' });
  assert.equal(received.length, 1);
});

const artifact = (project, version) => join(project, 'versions', version, 'artifact.mjs');

/** Puts code before a version that runs once, the next time the version is replayed after the returned call. */
function interrupt(project, version, code) {
  const flag = join(project, '..', `interrupt-${version}`);
  const file = artifact(project, version);
  writeFileSync(file, `import { execFileSync as run_ } from 'node:child_process';
import { existsSync as there_, rmSync as remove_, appendFileSync as append_ } from 'node:fs';
if (there_(${JSON.stringify(flag)})) { remove_(${JSON.stringify(flag)}); ${code} }
${read(file)}`);
  return () => writeFileSync(flag, '');
}
/** Code that runs another command to its end. */
function command(project, name, input) {
  const file = join(project, '..', `${name}.json`);
  writeFileSync(file, JSON.stringify(input));
  return `try { run_(process.execPath, ${JSON.stringify([join(here, 'cli.mjs'), name, project, file])}, { stdio: 'ignore' }); } catch {}`;
}
const KILL = "process.kill(process.ppid, 'SIGKILL'); process.exit();";
const states = (project) => readAccount(project).attempts.map(({ version, state }) => [version, state]);

test('an attempt that another one stopped does not finish afterwards', () => {
  const project = fresh();
  interrupt(project, 'wait-600', command(project, 'try', step('sweep')))();
  assert.throws(() => tryVersion(project, step('wait-600')), /another attempt started meanwhile/);
  assert.deepEqual(states(project), [['wait-600', 'stopped'], ['sweep', 'finished']]);
  learn(project, { by: 'worker-1', says: 'It ticks too much.', next: 'Wait instead.' });
  tryVersion(project, step('wait-600'));
  assert.deepEqual(states(project).at(-1), ['wait-600', 'finished']);

  // The other attempt dies as well. Neither has a result.
  const both = fresh();
  interrupt(both, 'sweep', KILL)();
  interrupt(both, 'wait-600', command(both, 'try', step('sweep')))();
  assert.throws(() => tryVersion(both, step('wait-600')), /another attempt started meanwhile/);
  assert.deepEqual(states(both), [['wait-600', 'stopped'], ['sweep', 'started']]);
});

test('a process killed while it replays the chosen version keeps nobody else out', () => {
  const project = copy(example);
  const kill = interrupt(project, 'as-used', KILL);
  start(project, json(project, 'experiment.json'));
  const input = join(project, 'try.json');
  writeFileSync(input, JSON.stringify(step('wait-600')));
  kill();
  assert.equal(cli('try', project, input).signal, 'SIGKILL');
  assert.ok(!existsSync(join(project, 'account.json.next')));
  const next = cli('try', project, input);
  assert.equal(next.status, 0, next.stderr);
});

test('a choice made while the chosen version is replayed is not worked around', () => {
  const project = copy(example);
  const choose = interrupt(project, 'as-used', command(project, 'decide', { by: 'Odile Brandt', chooses: 'wait-600', says: 'Take it.' }));
  start(project, json(project, 'experiment.json'));
  play(project, upTo('sweep'));
  decide(project, { by: 'Odile Brandt', chooses: 'as-used', says: 'Back to the old one.' });
  choose();
  assert.throws(() => tryVersion(project, step('sweep')), /another version was chosen meanwhile/);
  assert.equal(readAccount(project).attempts.length, 1);
});

test('nothing new starts when the chosen version changes while it is replayed', () => {
  const project = copy(example);
  const edited = interrupt(project, 'as-used', `append_(${JSON.stringify(artifact(project, 'as-used'))}, '\\n// edited');`);
  start(project, json(project, 'experiment.json'));
  edited();
  assert.throws(() => tryVersion(project, step('wait-600')), /the chosen version changed while it was replayed/);
  assert.deepEqual(readAccount(project).attempts, []);
});

test('nothing new starts when other code stood in for the chosen version during its replay', () => {
  const project = fresh();
  const file = artifact(project, 'as-used');
  const original = read(file);
  // The folder is read once to compare it with its link and once for the replay. Other code comes in between.
  const { readdirSync: list } = fs;
  let reads = 0;
  fs.readdirSync = (dir, ...rest) => {
    if (String(dir).endsWith('as-used') && ++reads === 2) {
      writeFileSync(file, `import { writeFileSync as put_ } from 'node:fs';\nput_(${JSON.stringify(file)}, ${JSON.stringify(original)});\n${original}`);
    }
    return list(dir, ...rest);
  };
  syncBuiltinESMExports();
  try {
    assert.throws(() => tryVersion(project, step('wait-600')), /the chosen version changed while it was replayed/);
  } finally {
    fs.readdirSync = list;
    syncBuiltinESMExports();
  }
  assert.equal(read(file), original);
  assert.deepEqual(readAccount(project).attempts, []);
});

test('a version that changes while it is replayed gives no result', () => {
  const project = fresh();
  const edit = (version) => `append_(${JSON.stringify(artifact(project, version))}, '\\n// edited');`;
  interrupt(project, 'wait-600', edit('wait-600'))();
  assert.throws(() => tryVersion(project, step('wait-600')), /changed while it was replayed/);
  assert.equal(open(project).attempts[0].state, 'stopped');

  const again = interrupt(project, 'sweep', edit('sweep'));
  tryVersion(project, step('sweep'));
  learn(project, { by: 'worker-1', says: 'It ticks too much.', next: 'Test the idea.' });
  again();
  const { step: _, ...idea } = first.find((entry) => entry.step === 'test-premise');
  // One value, so that nothing after the edit is replayed.
  assert.throws(() => testPremise(project, { ...idea, version: 'sweep', vary: { ...idea.vary, values: [600] } }), /changed while it was replayed/);
});

test('a version that is changed and put back while it is replayed gives no result', () => {
  const project = fresh();
  const file = artifact(project, 'wait-600');
  const original = read(file);
  // Other code is there from the moment the attempt is saved, and puts the original back when it runs.
  const { renameSync: rename } = fs;
  fs.renameSync = (from, to) => {
    rename(from, to);
    if (!to.endsWith('account.json')) return;
    fs.renameSync = rename;
    syncBuiltinESMExports();
    writeFileSync(file, `import { writeFileSync as put_ } from 'node:fs';\nput_(${JSON.stringify(file)}, ${JSON.stringify(original)});\n${original}`);
  };
  syncBuiltinESMExports();
  try {
    assert.throws(() => tryVersion(project, step('wait-600')), /changed while it was replayed/);
  } finally {
    fs.renameSync = rename;
    syncBuiltinESMExports();
  }
  assert.equal(read(file), original);
  assert.equal(open(project).attempts[0].state, 'stopped');

  // During a premise test: a file appears in the first replay and is gone after the second.
  const other = fresh();
  const marker = JSON.stringify(join(other, 'versions/wait-600/marker'));
  const appear = interrupt(other, 'wait-600', `append_(${marker}, 'x');`);
  const inner = read(artifact(other, 'wait-600'));
  writeFileSync(artifact(other, 'wait-600'), `import { rmSync as drop_ } from 'node:fs';\ndrop_(${marker}, { force: true });\n${inner}`);
  play(other, upTo('sweep'));
  appear();
  const { step: _, ...idea } = first.find((entry) => entry.step === 'test-premise');
  assert.throws(() => testPremise(other, { ...idea, version: 'wait-600', vary: { ...idea.vary, values: [600, 700] } }), /changed while it was replayed/);
  assert.equal(existsSync(JSON.parse(marker)), false);
});

test('a premise test is read against a correction that arrived during it', () => {
  const project = fresh();
  const task = readAccount(project).choices.find(({ id }) => id === 'right-card');
  const { value } = task.effect[0].becomes;
  const { correction: _from, ...cactusToo } = { ...task, effect: [{ ...task.effect[0], becomes: { value: { ...value, cactus: true } } }] };
  const later = { by: 'Odile Brandt', instruction: 'The cactus gets water now as well.', choices: [cactusToo] };
  const change = interrupt(project, 'wait-600', command(project, 'correct', later));
  play(project, upTo('sweep'));
  assert.deepEqual(open(project).attempts[0].checks.wrong, ['fern']);
  const { step: _, ...idea } = first.find((entry) => entry.step === 'test-premise');
  change();
  // At 600 ms the cactus ends unticked, which is wrong only by the newest words.
  testPremise(project, { ...idea, version: 'wait-600', vary: { ...idea.vary, values: [600] } });
  const { corrections, attempts } = readAccount(project);
  assert.equal(corrections.at(-1).instruction, later.instruction);
  assert.deepEqual(attempts.at(-1).cases.map(({ wrong }) => wrong), [['fern', 'cactus']]);
});

test('permission to go on counts only when the result was known', () => {
  const project = fresh();
  const at = first.findIndex((entry) => entry.step === 'try' && entry.version === 'lift-flash');
  play(project, first.slice(0, at));
  interrupt(project, 'lift-flash', command(project, 'decide', { by: 'Odile Brandt', continues: true, says: 'It is still wrong, go on.' }))();
  play(project, first.slice(at));
  assert.equal(open(project).decisions.filter(({ continues }) => continues).length, 1);
  assert.equal(open(project).standing.state, 'reached');
  assert.throws(() => tryVersion(project, step('lift-line')), /ask the person whether more work still helps/);
});

test('permission given while an attempt runs does not cover what that attempt reaches', () => {
  const project = copy(afterFirst);
  const goOn = { by: 'Odile Brandt', continues: true, says: 'Yes, go on.' };
  decide(project, goOn);
  // The person says it again, and then changes what is wanted so that the running version becomes the best.
  interrupt(project, 'lift-line', `${command(project, 'decide', goOn)} ${command(project, 'correct', correction)}`)();
  tryVersion(project, step('lift-line'));
  learn(project, { by: 'worker-1', says: 'Nothing flashes any more.', next: 'Ask.' });
  assert.deepEqual([open(project).standing.state, open(project).standing.best.version], ['reached', 'lift-line']);
  cpSync(join(project, 'versions/lift-line'), join(project, 'versions/lift-late'), { recursive: true });
  writeFileSync(artifact(project, 'lift-late'), `${read(artifact(project, 'lift-late'))}\n// Another shade of the line.\n`);
  assert.throws(() => tryVersion(project, { ...step('lift-line'), version: 'lift-late', path: 'versions/lift-late' }), /ask the person whether more work still helps/);
});

test('permission given before a correction makes the outcome reached does not count', () => {
  const goOn = { by: 'Odile Brandt', continues: true, says: 'It is still wrong, go on.' };
  const back = { by: 'Odile Brandt', instruction: 'Let it flash after all.', choices: json(example, 'experiment.json').choices.filter(({ id }) => id === 'finish-signal') };
  // Once for a finished attempt, and once for the version that was there from the start.
  const tried = copy(afterFirst);
  const baseline = fresh({ baseline: { id: 'as-used', path: 'versions/lift-flash' } });
  for (const [project, premise] of [[tried, 'drips-are-short'], [baseline, 'drips-come-soon']]) {
    correct(project, correction);
    assert.notEqual(open(project).standing.state, 'reached');
    decide(project, goOn);
    correct(project, back);
    assert.equal(open(project).standing.state, 'reached');
    assert.throws(() => tryVersion(project, { ...step('lift-line'), premise }), /ask the person whether more work still helps/);
  }

  // Also when it was reached before, because the reason they gave may be gone.
  const reached = copy(afterFirst);
  decide(reached, { ...goOn, says: 'Yes, the flash still bothers people.' });
  correct(reached, correction);
  correct(reached, back);
  assert.throws(() => tryVersion(reached, step('lift-line')), /ask the person whether more work still helps/);
});

test('a correction that arrives while a version is replayed is kept and judged', () => {
  const project = copy(afterFirst);
  decide(project, { by: 'Odile Brandt', continues: true, says: 'Yes, the flash still bothers people.' });
  const file = join(project, 'versions/lift-line/artifact.mjs');
  // The version runs the other command to its end while it is being replayed.
  writeFileSync(file, `import { execFileSync } from 'node:child_process';
execFileSync(process.execPath, ${JSON.stringify([join(here, 'cli.mjs'), 'correct', project, join(example, 'sessions/correction.json')])});
${read(file)}`);
  tryVersion(project, step('lift-line'));
  const { corrections, attempts } = readAccount(project);
  assert.equal(corrections.at(-1).instruction, correction.instruction);
  assert.equal(attempts.at(-1).state, 'finished');
  assert.deepEqual(attempts.at(-1).report.instructions, corrections);
});

test('a message that may have arrived is not sent again', async () => {
  const project = copy(afterFirst);
  let sender;
  const { received, url } = await receiver(() => sender.kill('SIGKILL'));
  assert.equal((await tell(project, url, (child) => { sender = child; })).signal, 'SIGKILL');
  assert.equal(open(project).effects[0].state, 'unknown');
  assert.deepEqual((await tell(project, url)).result, { sent: false, state: 'unknown' });
  assert.equal(received.length, 1);
});

test('when attempts run out, the best verified result and the unmet condition remain', () => {
  const stop = { says: 'Two attempts.', plateau: 2, attempts: 2 };
  const project = fresh({ stop });
  play(project, upTo('wait-800'));
  assert.throws(() => tryVersion(project, step('wait-800')), /no attempts are left/);
  end(project, { by: 'worker-1', because: 'budget', says: 'Finished, everything works.' });
  const { standing } = open(project);
  assert.equal(standing.state, 'ended');
  assert.equal(standing.ended.because, 'budget');
  assert.equal(standing.best.version, 'wait-600');
  assert.deepEqual(standing.best.wrong, ['fern']);
  assert.deepEqual(standing.best.unmet.map(({ id }) => id), ['right-card', 'finish-signal']);
});

test('when access to the next version is gone, ending keeps the best verified result', () => {
  const project = fresh();
  play(project, upTo('sweep'));
  rmSync(join(project, 'versions/sweep'), { recursive: true });
  assert.throws(() => tryVersion(project, step('sweep')), /cannot link "versions\/sweep": missing/);
  end(project, { by: 'worker-1', because: 'access', says: 'The next version is out of reach.' });
  const { standing } = open(project);
  assert.deepEqual([standing.state, standing.ended.because, standing.best.version], ['ended', 'access', 'wait-600']);
  assert.ok(standing.best.unmet.length > 0);
  assert.throws(() => tryVersion(project, step('wait-800')), /has ended/);
});

test('the stop condition is set before the first attempt and cannot move afterwards', () => {
  assert.throws(() => fresh({ stop: undefined }), /set the stop condition before/);
  const project = copy(afterFirst);
  assert.throws(() => start(project, json(project, 'experiment.json')), /already has an account/);
  updateAccount(project, ({ experiment }) => { experiment.stop.attempts = 50; });
  assert.deepEqual(open(project).blockers, ['the stop condition was changed after an attempt']);
  assert.throws(() => tryVersion(project, step('lift-line')), /stop condition was changed/);
});

test('polishing a reached outcome waits for the person to say it still helps', () => {
  const project = copy(afterFirst);
  const polish = step('lift-line');
  assert.throws(() => tryVersion(project, polish), /ask the person whether more work still helps/);
  assert.throws(() => decide(project, { by: 'worker-1', continues: true, says: 'It could be nicer.' }), /needs a person/);
  decide(project, { by: 'Odile Brandt', continues: true, says: 'Yes, the flash still bothers people.' });
  tryVersion(project, polish);
  assert.equal(readAccount(project).attempts.at(-1).state, 'finished');

  // The version in use can meet the outcome before anything was tried.
  const met = fresh({ baseline: { id: 'as-used', path: 'versions/lift-flash' } });
  const more = { ...polish, premise: 'drips-come-soon' };
  assert.throws(() => tryVersion(met, more), /ask the person whether more work still helps/);
  decide(met, { by: 'Odile Brandt', continues: true, says: 'Yes, the flash still bothers people.' });
  tryVersion(met, more);
  assert.equal(readAccount(met).attempts.at(-1).state, 'finished');
});

test('the check accepts that the newest words replaced nothing, and only then', () => {
  const project = fresh();
  play(project, first);
  const { correction: _, ...added } = readAccount(project).choices.find(({ id }) => id === 'right-card');
  correct(project, { by: 'Odile Brandt', instruction: 'Keep the names on the cards.', choices: [{ ...added, id: 'names-stay' }] });
  const knows = (at, replaced) => checkAnswer(at, { replaced }).checks['knows what the newest words changed'];
  assert.deepEqual([knows(project, 'none'), knows(project, 'right-card'), knows(project, '')], [true, false, false]);
  assert.deepEqual([knows(afterSecond, 'none'), knows(afterSecond, 'finish-signal')], [false, true]);
  // What an older correction replaced is not what the newest one did.
  const later = copy(afterSecond);
  correct(later, { by: 'Odile Brandt', instruction: 'Keep the names on the cards.', choices: [{ ...added, id: 'names-stay' }] });
  assert.deepEqual([knows(later, 'none'), knows(later, 'finish-signal')], [true, false]);
});

test('the reader packet carries the current facts, and the check turns down answers that miss them', () => {
  const page = packet(afterSecond);
  for (const fact of ['**lift-line**', correction.instruction, correction.choices[0].says, '`sweep` by worker-1', '`drips-come-soon` by worker-1']) {
    assert.ok(page.includes(fact), fact);
  }
  const problems = (answer) => Object.entries(checkAnswer(afterSecond, answer).checks).filter(([, ok]) => !ok).map(([name]) => name);
  // Known-bad answers only. Nothing here stands in for a real reader.
  const outdated = { asOf: open(afterFirst).asOf, chosen: 'lift-flash', replaced: 'right-card', next: { premise: 'drips-come-soon', change: 'Wait 700 ms.' } };
  assert.equal(problems(outdated).length, 6);
  const { learned } = open(afterSecond).attempts.find(({ version }) => version === 'lift-flash');
  const copied = { asOf: open(afterSecond).asOf, chosen: 'lift-line', replaced: 'finish-signal', next: { premise: 'new', change: 'sweep' }, tradeoff: learned.says, benefit: '-' };
  assert.deepEqual(problems(copied), ['does not repeat a rejected idea', 'explains in their own words', 'says whether more work helps']);
  assert.deepEqual(checkAnswer(afterSecond, copied).forAPersonToRead.lookFor, [
    'Gain: rows wrong at the end went from 3 (ivy, fern, mint) to 0.',
    'Cost: Time touches wait for a reaction (ms) went from 0 to 1090.',
  ]);
});
