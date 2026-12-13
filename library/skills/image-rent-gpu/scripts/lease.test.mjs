import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const LEASE = join(here, 'lease.mjs');
const rental = verb => [process.execPath, join(here, 'mock-rental.test-helper.mjs'), verb, ...(verb === 'rent' ? [] : ['{lease}'])];
const SLEEP = ['-e', 'require("fs").writeFileSync(process.env.PID_FILE, String(process.pid)); setTimeout(() => {}, 60000)'];

function setup(t, { maxMinutes = 5, env = {} } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'lease-test-'));
  const config = join(dir, 'config.json');
  writeFileSync(config, JSON.stringify({
    rental: { rent: rental('rent'), release: rental('release'), status: rental('status') },
    gate: [process.execPath, join(here, 'mock-gate.test-helper.mjs')],
    tool: 'gpu.rent', gpu: { memory_gb: 24 }, max_minutes: maxMinutes,
  }));
  const files = { dir, config, record: join(dir, 'rental.json'), ledger: join(dir, 'ledger.json'), gateLog: join(dir, 'gate.jsonl'), pid: join(dir, 'child.pid') };
  const childEnv = { ...process.env, MOCK_LEDGER: files.ledger, MOCK_GATE_LOG: files.gateLog, PID_FILE: files.pid, ...env };
  // runWith names the record another way: a path relative to `cwd`, or through a link.
  const runWith = ({ record = files.record, cwd } = {}, ...args) => {
    const proc = spawn(process.execPath, [LEASE, '--config', config, '--record', record, ...args], { cwd, env: childEnv, stdio: ['ignore', 'ignore', 'pipe'] });
    proc.done = new Promise(resolve => proc.on('exit', code => resolve(code)));
    return proc;
  };
  const run = (...args) => runWith({}, ...args);
  const read = path => JSON.parse(readFileSync(path, 'utf8'));
  const ledger = () => (existsSync(files.ledger) ? read(files.ledger).leases : {});
  const record = () => read(files.record);
  const gateLog = () => readFileSync(files.gateLog, 'utf8').trim().split('\n').map(line => JSON.parse(line));
  // The child creates its pid file before it writes the number, and a pid of 0 would mean this test's own group.
  const childPid = () => (existsSync(files.pid) ? Number(readFileSync(files.pid, 'utf8')) : 0);
  t.after(() => {
    if (childPid() > 0) try { process.kill(childPid(), 'SIGKILL'); } catch { /* already gone */ }
    rmSync(dir, { recursive: true, force: true });
  });
  return { files, run, runWith, ledger, record, gateLog, childPid, env: childEnv };
}

const active = ledger => Object.values(ledger).filter(l => l.state !== 'released');
// Whether `pid` can still run: a zombie cannot, and where nothing reaps orphans it stays, so it counts as gone.
const alive = pid => {
  const stat = spawnSync('ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' }).stdout.trim();
  return stat !== '' && !stat.startsWith('Z');
};

async function until(check, ms = 10_000) {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error('timed out');
    await new Promise(r => setTimeout(r, 25));
  }
}

test('a command that succeeds leaves no rental active and records the run as done', async t => {
  const s = setup(t);
  assert.equal(await s.run('--', process.execPath, '-e', 'process.exit(0)').done, 0);
  assert.equal(Object.keys(s.ledger()).length, 1);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'done']]);
});

test('a command that fails still releases the rental and keeps its exit code', async t => {
  const s = setup(t);
  assert.equal(await s.run('--', process.execPath, '-e', 'process.exit(7)').done, 7);
  assert.equal(Object.keys(s.ledger()).length, 1);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end, l.exit_code]), [['released', 'failed', 7]]);
});

test('a stopped run stops the command, then releases the rental', async t => {
  const s = setup(t);
  const proc = s.run('--', process.execPath, ...SLEEP);
  await until(() => s.childPid() > 0);
  const pid = s.childPid();
  proc.kill('SIGTERM');
  const late = new Promise(resolve => setTimeout(() => resolve('still running 15s after the stop'), 15_000).unref());
  assert.equal(await Promise.race([proc.done, late]), 143);
  assert.equal(alive(pid), false);
  assert.equal(Object.keys(s.ledger()).length, 1);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'stopped']]);
});

test('a rental left active by a killed run is released by the next run before it rents again', async t => {
  const s = setup(t);
  const proc = s.run('--', process.execPath, ...SLEEP);
  await until(() => s.childPid() > 0);
  proc.kill('SIGKILL');
  await proc.done;
  assert.equal(active(s.ledger()).length, 1);

  assert.equal(await s.run('--', process.execPath, '-e', '').done, 0);
  assert.equal(Object.keys(s.ledger()).length, 2);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'recovered'], ['released', 'done']]);
});

test('release-only releases what a killed run left and rents nothing', async t => {
  const s = setup(t);
  const proc = s.run('--', process.execPath, ...SLEEP);
  await until(() => s.childPid() > 0);
  proc.kill('SIGKILL');
  await proc.done;

  assert.equal(await s.run('--release-only').done, 0);
  assert.equal(Object.keys(s.ledger()).length, 1);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'recovered']]);
});

test('a command still running past the approved minutes is stopped and its rental released', async t => {
  const s = setup(t, { maxMinutes: 0.005 });
  assert.equal(await s.run('--', process.execPath, ...SLEEP).done, 124);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'over-time']]);
});

for (const status of ['Waiting', 'Refused', 'Busy', 'AlreadyStarted', 'Settled', 'Paused']) {
  test(`a spend gate that answers ${status} rents nothing and runs nothing`, async t => {
    const s = setup(t, { env: { MOCK_GATE_ASK: status } });
    assert.equal(await s.run('--', process.execPath, ...SLEEP).done, 2);
    assert.deepEqual(s.ledger(), {});
    assert.equal(existsSync(s.files.pid), false);
    assert.deepEqual(s.gateLog().map(r => r.phase), ['ask']);
  });
}

test('the gate is asked for the approved minutes before the rental and told the real cost after it', async t => {
  const s = setup(t, { maxMinutes: 2.5, env: { MOCK_COST: '1500000' } });
  assert.equal(await s.run('--', process.execPath, '-e', '').done, 0);
  const [ask, settle] = s.gateLog();
  assert.deepEqual(ask, { phase: 'ask', tool: 'gpu.rent', units: 3 });
  assert.deepEqual([settle.phase, settle.call, settle.units, settle.cost_micros], ['settle', 'call-1', 1, 1500000]);
  assert.equal(s.record().leases[0].settle, 'Settled');
});

test('a real cost of zero and a cost the service did not report are recorded apart', async t => {
  const zero = setup(t, { env: { MOCK_COST: '0' } });
  const none = setup(t, { env: { MOCK_COST: 'none' } });
  assert.equal(await zero.run('--', process.execPath, '-e', '').done, 0);
  assert.equal(await none.run('--', process.execPath, '-e', '').done, 0);
  assert.equal(zero.record().leases[0].cost_micros, 0);
  assert.equal(none.record().leases[0].cost_micros, null);
  assert.equal(zero.gateLog()[1].cost_micros, 0);
  assert.equal(none.gateLog()[1].cost_micros, null);
});

test('a release the service does not confirm fails the run and a later run releases it', async t => {
  const s = setup(t, { env: { MOCK_STUCK_RELEASES: '3' } });
  assert.equal(await s.run('--', process.execPath, '-e', '').done, 3);
  assert.equal(active(s.ledger()).length, 1);
  assert.equal(s.record().leases[0].state, 'active');

  assert.equal(await s.run('--release-only').done, 0);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end]), [['released', 'done']]);
});

test('a refused rental is recorded as not rented, and a rental with no lease id is left for the check to flag', async t => {
  const refused = setup(t, { env: { MOCK_RENT: 'refuse' } });
  const garbled = setup(t, { env: { MOCK_RENT: 'garbled' } });
  assert.equal(await refused.run('--', process.execPath, '-e', '').done, 1);
  assert.equal(await garbled.run('--', process.execPath, '-e', '').done, 1);
  assert.equal(existsSync(refused.files.pid) || existsSync(garbled.files.pid), false);
  assert.deepEqual(refused.record().leases.map(l => [l.lease, l.state]), [[null, 'not-rented']]);
  assert.deepEqual(garbled.record().leases.map(l => [l.lease, l.state]), [[null, 'requested']]);
  assert.equal(active(garbled.ledger()).length, 1);
});

// A run killed while its command runs leaves one active rental, as the service and the record both show.
async function killedRun(s) {
  const proc = s.run('--', process.execPath, ...SLEEP);
  await until(() => s.childPid() > 0);
  proc.kill('SIGKILL');
  await proc.done;
  assert.deepEqual(s.record().leases.map(l => l.state), ['active']);
}

const settles = s => s.gateLog().filter(r => r.phase === 'settle');

test('a requested rental with no lease id blocks recovery and renting, after active rentals are released and settled', async t => {
  const s = setup(t);
  await killedRun(s);
  const record = s.record();
  record.leases.push({ lease: null, state: 'requested', requested_at: '2026-01-01T00:00:00.000Z', call: 'call-2' });
  writeFileSync(s.files.record, JSON.stringify(record));

  assert.equal(await s.run('--release-only').done, 3);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.settle]), [['released', 'Settled'], ['requested', undefined]]);
  assert.equal(await s.run('--', process.execPath, '-e', '').done, 3);
  assert.equal(Object.keys(s.ledger()).length, 1);
  assert.deepEqual(s.gateLog().map(r => r.phase), ['ask', 'settle']);
});

test('a rental released by recovery is settled with the spend gate under its call id, its unreported cost kept apart from zero', async t => {
  for (const [cost, expected] of [['1500000', 1500000], ['none', null]]) {
    const s = setup(t, { env: { MOCK_COST: cost } });
    await killedRun(s);
    assert.equal(await s.run('--release-only').done, 0);
    assert.deepEqual(settles(s).map(r => [r.call, r.cost_micros]), [['call-1', expected]]);
    assert.equal(s.record().leases[0].settle, 'Settled');
  }
});

test('a settlement that fails is not marked done and the next run settles the same call once', async t => {
  const s = setup(t);
  await killedRun(s);
  s.env.MOCK_GATE_SETTLE = 'fail';
  assert.equal(await s.run('--release-only').done, 0);
  assert.deepEqual([s.record().leases[0].state, s.record().leases[0].settle], ['released', undefined]);
  delete s.env.MOCK_GATE_SETTLE;
  assert.equal(await s.run('--release-only').done, 0);
  assert.equal(await s.run('--release-only').done, 0);
  assert.deepEqual(settles(s).map(r => r.call), ['call-1', 'call-1']);
  assert.equal(s.record().leases[0].settle, 'Settled');
});

test('a rent command that fails or dies without the service refusing leaves the request blocking every later run', async t => {
  for (const [mode, rented] of [['crash', 1], ['fail', 0]]) {
    const s = setup(t, { env: { MOCK_RENT: mode } });
    assert.equal(await s.run('--', process.execPath, '-e', '').done, 1);
    assert.deepEqual(s.record().leases.map(l => [l.lease, l.state]), [[null, 'requested']]);
    delete s.env.MOCK_RENT;
    assert.equal(await s.run('--release-only').done, 3);
    assert.equal(await s.run('--', process.execPath, '-e', '').done, 3);
    assert.equal(Object.keys(s.ledger()).length, rented, mode);
    assert.deepEqual(s.gateLog().map(r => r.phase), ['ask'], mode);
  }
  const refused = setup(t, { env: { MOCK_RENT: 'refuse' } });
  assert.equal(await refused.run('--', process.execPath, '-e', '').done, 1);
  delete refused.env.MOCK_RENT;
  assert.equal(await refused.run('--', process.execPath, '-e', '').done, 0);
  assert.deepEqual(refused.record().leases.map(l => l.state), ['not-rented', 'released']);
});

// The command's first process starts one that ignores SIGTERM, writes both pids, and then either exits at once or
// waits to be stopped and exits as soon as it gets SIGTERM.
const leader = exitAtOnce => `
  const fs = require('fs');
  const { spawn } = require('child_process');
  spawn(process.execPath, ['-e', 'process.on("SIGTERM", () => {}); require("fs").writeFileSync(process.env.GRANDCHILD_FILE, String(process.pid)); setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  const started = () => { try { return fs.readFileSync(process.env.GRANDCHILD_FILE, 'utf8') !== ''; } catch { return false; } };
  const wait = setInterval(() => {
    if (!started()) return;
    clearInterval(wait);
    fs.writeFileSync(process.env.PID_FILE, String(process.pid));
    ${exitAtOnce ? 'process.exit(0);' : 'process.on("SIGTERM", () => process.exit(0)); setInterval(() => {}, 1000);'}
  }, 10);`;

function withGrandchild(t) {
  const s = setup(t);
  const file = join(dirname(s.files.pid), 'grandchild.pid');
  Object.assign(s.env, { GRANDCHILD_FILE: file, MOCK_WATCH_PID: file });
  // Kept once read: the run folder, and the file with it, is gone by the time the cleanup runs.
  let seen = 0;
  const pid = () => {
    if (seen === 0 && existsSync(file)) seen = Number(readFileSync(file, 'utf8'));
    return seen;
  };
  t.after(() => { if (seen > 0) try { process.kill(seen, 'SIGKILL'); } catch { /* already gone */ } });
  return { s, pid };
}

test('a stopped run kills a process its command started that ignores SIGTERM before it releases the rental', async t => {
  const { s, pid } = withGrandchild(t);
  const proc = s.run('--', process.execPath, '-e', leader(false));
  await until(() => s.childPid() > 0 && pid() > 0);
  proc.kill('SIGTERM');
  assert.equal(await proc.done, 143);
  assert.equal(alive(pid()), false);
  assert.deepEqual(Object.values(s.ledger()).map(l => [l.state, l.watched_alive]), [['released', false]]);
});

test('a command whose first process exits leaves no process it started running past the rental', async t => {
  const { s, pid } = withGrandchild(t);
  const code = await s.run('--', process.execPath, '-e', leader(true)).done;
  assert.ok(pid() > 0);
  assert.equal(code, 0);
  assert.equal(alive(pid()), false);
  assert.deepEqual(Object.values(s.ledger()).map(l => [l.state, l.watched_alive]), [['released', false]]);
});

// The command's group outlives its first process, held by a keeper outside the group (group.test-helper.py).
function heldGroup(t, mode) {
  const s = setup(t);
  const pidsFile = join(dirname(s.files.pid), 'held.pids');
  // Read before the run folder goes: setup's own cleanup removes it first.
  let pids = [];
  let group = 0;
  t.after(() => {
    // The keeper's group holds the standbys; ending it first leaves nothing to rejoin the command's group.
    if (pids[0] > 0) try { process.kill(-pids[0], 'SIGKILL'); } catch { /* already gone */ }
    if (group > 0) try { process.kill(-group, 'SIGKILL'); } catch { /* already gone */ }
  });
  const run = () => {
    const started = Date.now();
    const proc = s.run('--', 'python3', '-I', join(here, 'group.test-helper.py'), mode, pidsFile);
    const deadline = new Promise(resolve => setTimeout(() => { proc.kill('SIGKILL'); resolve('still running after 40s'); }, 40_000).unref());
    return Promise.race([proc.done, deadline]).then(code => {
      if (existsSync(pidsFile)) pids = readFileSync(pidsFile, 'utf8').split(' ').map(Number);
      group = s.childPid();
      return { code, seconds: (Date.now() - started) / 1000 };
    });
  };
  return { s, run, pids: () => pids };
}

test('a group left with only an unreaped zombie counts as ended, so the rental is released and settled at once', { timeout: 60_000 }, async t => {
  const { s, run, pids } = heldGroup(t, 'zombie');
  const { code, seconds } = await run();
  assert.equal(code, 0);
  assert.ok(seconds < 10, `took ${seconds}s`);
  const zombie = spawnSync('ps', ['-o', 'stat=', '-p', String(pids()[1])], { encoding: 'utf8' }).stdout.trim();
  assert.match(zombie, /^Z/, 'the zombie is still in the group while the rental is released');
  assert.deepEqual(Object.values(s.ledger()).map(l => l.state), ['released']);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end, l.settle, l.left_running]), [['released', 'done', 'Settled', undefined]]);
});

test('a group that still runs after SIGKILL does not hold the rental: it is released and settled and the run ends with 3', { timeout: 60_000 }, async t => {
  const { s, run } = heldGroup(t, 'joiners');
  const { code, seconds } = await run();
  assert.equal(code, 3);
  assert.ok(seconds >= 15 && seconds < 40, `took ${seconds}s`);
  assert.deepEqual(Object.values(s.ledger()).map(l => l.state), ['released']);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.settle, l.left_running]), [['released', 'Settled', true]]);
});

test('a run holding the record keeps it: another run on the same record, however it names it, touches nothing and ends with 3', async t => {
  const s = setup(t);
  const go = join(s.files.dir, 'go');
  const waitForGo = `const fs = require('fs'); fs.writeFileSync(process.env.PID_FILE, String(process.pid));
    const wait = setInterval(() => { if (fs.existsSync(${JSON.stringify(go)})) clearInterval(wait); }, 20);`;
  const first = s.run('--', process.execPath, '-e', waitForGo);
  await until(() => s.childPid() > 0);
  const before = readFileSync(s.files.record, 'utf8');
  const linked = join(tmpdir(), `lease-link-${process.pid}-${Date.now()}`);
  symlinkSync(s.files.dir, linked);
  t.after(() => rmSync(linked, { force: true }));

  assert.equal(await s.runWith({ cwd: s.files.dir, record: 'rental.json' }, '--', process.execPath, '-e', '').done, 3);
  assert.equal(await s.runWith({ record: join(linked, 'rental.json') }, '--release-only').done, 3);
  assert.equal(await s.runWith({ record: `${s.files.dir}/./rental.json` }, '--release-only').done, 3);
  assert.equal(readFileSync(s.files.record, 'utf8'), before);
  assert.deepEqual(Object.values(s.ledger()).map(l => l.state), ['active']);
  assert.deepEqual(s.gateLog().map(r => r.phase), ['ask']);

  writeFileSync(go, '');
  assert.equal(await first.done, 0);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.end, l.settle]), [['released', 'done', 'Settled']]);
  assert.equal(existsSync(`${s.files.record}.lock`), false);
});

test('a lock a killed run left is taken over once: concurrent recoveries release and settle its rental once and leave no lock', async t => {
  const s = setup(t);
  await killedRun(s);
  const lockFile = `${s.files.record}.lock`;
  assert.equal(existsSync(lockFile), true);

  const codes = await Promise.all([s.run('--release-only').done, s.run('--release-only').done]);
  assert.ok(codes.includes(0) && codes.every(c => c === 0 || c === 3), `exit codes ${codes}`);
  assert.deepEqual(active(s.ledger()), []);
  assert.deepEqual(s.record().leases.map(l => [l.state, l.settle]), [['released', 'Settled']]);
  assert.equal(settles(s).length, 1);
  assert.deepEqual(readdirSync(s.files.dir).filter(f => f.startsWith('rental.json.')), []);

  assert.equal(await s.run('--', process.execPath, '-e', '').done, 0);
  assert.equal(Object.keys(s.ledger()).length, 2);
});

test('a lock whose holder is a zombie nothing reaps counts as stale and is taken over', async t => {
  const s = setup(t);
  const pidsFile = join(s.files.dir, 'held.pids');
  const helper = spawnSync('python3', ['-I', join(here, 'group.test-helper.py'), 'zombie', pidsFile], {
    detached: true, stdio: 'ignore', env: { ...process.env, PID_FILE: join(s.files.dir, 'helper.pid') },
  });
  assert.equal(helper.status, 0);
  const [keeper, zombie] = readFileSync(pidsFile, 'utf8').split(' ').map(Number);
  t.after(() => { try { process.kill(-keeper, 'SIGKILL'); } catch { /* already gone */ } });
  assert.match(spawnSync('ps', ['-o', 'stat=', '-p', String(zombie)], { encoding: 'utf8' }).stdout.trim(), /^Z/);
  writeFileSync(`${s.files.record}.lock`, JSON.stringify({ pid: zombie, token: 'held-by-a-zombie', started_at: '2026-01-01T00:00:00.000Z' }));

  assert.equal(await s.run('--', process.execPath, '-e', '').done, 0);
  assert.equal(existsSync(`${s.files.record}.lock`), false);
  assert.deepEqual(s.record().leases.map(l => l.state), ['released']);
});

test('a file where the lock goes that is not a lock blocks every run and is left as it is', async t => {
  const s = setup(t);
  writeFileSync(`${s.files.record}.lock`, 'not a lock');
  assert.equal(await s.run('--', process.execPath, '-e', '').done, 3);
  assert.equal(await s.run('--release-only').done, 3);
  assert.equal(readFileSync(`${s.files.record}.lock`, 'utf8'), 'not a lock');
  assert.deepEqual(s.ledger(), {});
});
