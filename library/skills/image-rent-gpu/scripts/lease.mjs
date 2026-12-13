#!/usr/bin/env node
// Runs one command on a rented GPU and releases the rental however the command ends.
import { spawn, spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import {
  existsSync, linkSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, unlinkSync, writeFileSync,
} from 'node:fs';
import { constants } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const usage = `Usage: node lease.mjs --config <config.json> --record <rental.json> -- <command...>
       node lease.mjs --config <config.json> --record <rental.json> --release-only
Exit codes: 0 done, the command's own code when it fails, 2 the spend gate did not start the call,
3 a rental is not confirmed released, a requested rental has no lease id, a process the command started
outlived SIGKILL (the rental is still released), or another run holds the record's lock, 124 over the approved minutes,
143 stopped, 1 usage or rental error.`;

const GRACE_MS = 10_000;
const KILL_WAIT_MS = 5_000;
const RELEASE_TRIES = 3;

function readConfig(path) {
  const c = JSON.parse(readFileSync(path, 'utf8'));
  const argv = v => Array.isArray(v) && v.length > 0 && v.every(s => typeof s === 'string');
  for (const k of ['rent', 'release', 'status']) if (!argv(c.rental?.[k])) throw new Error(`config: rental.${k} must be a command (a non-empty list of strings)`);
  if (!argv(c.gate)) throw new Error('config: gate must be a command (a non-empty list of strings)');
  if (typeof c.tool !== 'string' || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(c.tool)) throw new Error('config: tool must be 1 to 64 ASCII letters, digits, ".", "_" or "-", starting with a letter or digit');
  if (!(typeof c.max_minutes === 'number' && c.max_minutes > 0)) throw new Error('config: max_minutes must be a positive number');
  if (typeof c.gpu !== 'object' || c.gpu === null) throw new Error('config: gpu must be an object');
  return c;
}

function readRecord(path) {
  try { return JSON.parse(readFileSync(path, 'utf8')); } catch (e) { if (e.code === 'ENOENT') return { leases: [] }; throw e; }
}

// Only the run holding the record's lock writes it; the temporary name carries the run's token all the same.
const token = randomUUID();

function writeRecord(path, record) {
  const tmp = `${path}.${token}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(record, null, 2)}\n`);
  renameSync(tmp, path);
}

// A process state that can still run: neither a zombie (Z) nor dead (X, x).
const runs = state => !/^[ZXx]/.test(state);

// Whether `pid` can still run. A zombie cannot, and where nothing reaps orphans it stays, so it counts as gone.
// When its state cannot be read, it counts as running.
function pidRunning(pid) {
  try { process.kill(pid, 0); } catch (error) { if (error.code === 'ESRCH') return false; }
  if (existsSync('/proc/self/stat')) {
    let stat;
    try { stat = readFileSync(`/proc/${pid}/stat`, 'utf8'); } catch { return existsSync(`/proc/${pid}`); }
    return runs(stat.slice(stat.lastIndexOf(')') + 2));
  }
  const ps = spawnSync('ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' });
  if (ps.error || ps.status === null) return true;
  const state = ps.stdout.trim();
  return state !== '' && runs(state);
}

// Creates the lock file `path` holding this run's pid and token, whole or not at all: the content is written to a
// file of its own first and linked into place, so no reader ever sees a half-written lock. False when it exists.
function link(path) {
  const tmp = `${path}.${process.pid}.${token}.tmp`;
  writeFileSync(tmp, JSON.stringify({ pid: process.pid, token, started_at: new Date().toISOString() }));
  try { linkSync(tmp, path); return true; } catch (error) { if (error.code === 'EEXIST') return false; throw error; } finally { rmSync(tmp, { force: true }); }
}

// The lock in `path`: null when there is none, 'unknown' when the file is not a lock this script wrote.
function readLock(path) {
  try {
    const lock = JSON.parse(readFileSync(path, 'utf8'));
    return Number.isSafeInteger(lock?.pid) && lock.pid > 0 && typeof lock.token === 'string' ? lock : 'unknown';
  } catch (error) { return error.code === 'ENOENT' ? null : 'unknown'; }
}

function unlinkMine(path) {
  if (readLock(path)?.token === token) unlinkSync(path);
}

// Takes the lock `path`, or says why not. A lock whose holder cannot run any more (killed, or a zombie nothing
// reaps) is taken over, under a second lock so two runs taking over the same stale lock cannot remove each other's.
function lock(path) {
  const recover = `${path}.recover`;
  for (let tries = 0; tries < 5; tries++) {
    if (link(path)) return null;
    const held = readLock(path);
    if (held === null) continue;
    if (held === 'unknown') return `${path} is not a lock this script wrote; remove it once no run uses the record`;
    if (pidRunning(held.pid)) return `another run (pid ${held.pid}) holds the lock of the rental record`;
    if (!link(recover)) {
      const other = readLock(recover);
      if (other === 'unknown') return `${recover} is not a lock this script wrote; remove it once no run uses the record`;
      if (other !== null && pidRunning(other.pid)) return `another run (pid ${other.pid}) is taking over the record's stale lock`;
      // A run killed while taking over left it: move it out of the way and remove it only if it is still that one.
      if (other !== null) {
        const moved = `${recover}.${token}.stale`;
        try { renameSync(recover, moved); } catch { continue; }
        if (readLock(moved)?.token === other.token) unlinkSync(moved);
        else try { linkSync(moved, recover); } catch { /* a newer one took its place */ } finally { rmSync(moved, { force: true }); }
      }
      continue;
    }
    try {
      if (readLock(path)?.token === held.token) unlinkSync(path);
      if (link(path)) return null;
    } finally { unlinkMine(recover); }
  }
  return `the lock of the rental record kept changing hands; try again`;
}

function call(argv, input, lease) {
  return new Promise(resolve => {
    const args = argv.map(a => (lease === undefined ? a : a.replaceAll('{lease}', lease)));
    const child = spawn(args[0], args.slice(1), { stdio: ['pipe', 'pipe', 'inherit'] });
    let out = '';
    child.stdout.on('data', d => { out += d; });
    child.on('error', error => resolve({ code: null, out, error }));
    child.on('close', code => resolve({ code, out }));
    child.stdin.end(input === undefined ? '' : JSON.stringify(input));
  });
}

function parsed(result) {
  if (result.code !== 0) return null;
  try { return JSON.parse(result.out); } catch { return null; }
}

async function release(config, entry) {
  for (let i = 0; i < RELEASE_TRIES; i++) {
    await call(config.rental.release, undefined, entry.lease);
    const status = parsed(await call(config.rental.status, undefined, entry.lease));
    if (status?.state === 'released') {
      entry.state = 'released';
      entry.released_at = new Date().toISOString();
      entry.cost_micros = Number.isSafeInteger(status.cost_micros) && status.cost_micros >= 0 ? status.cost_micros : null;
      delete entry.release_error;
      return true;
    }
    entry.release_error = `status after release: ${status ? JSON.stringify(status) : 'no answer'}`;
  }
  return false;
}

// Tells the gate the real cost of a released rental under its call id. Only the gate's `Settled` marks it done, so a
// settlement that failed or never ran is sent again by the next sweep.
async function settle(config, recordPath, record, entry) {
  const seconds = (Date.parse(entry.released_at) - Date.parse(entry.rented_at)) / 1000;
  const answer = parsed(await call(config.gate, {
    phase: 'settle', tool: config.tool, call: entry.call,
    units: Math.max(1, Math.ceil(seconds / 60)), cost_micros: entry.cost_micros ?? null,
  }));
  if (answer?.status === 'Settled') entry.settle = 'Settled';
  else console.error(`lease: the spend gate did not settle rental ${entry.lease} (${answer ? answer.status : 'no answer'}); the next run sends it again`);
  writeRecord(recordPath, record);
}

// Before anything else: release what a killed run left active, settle every released rental the gate has not
// settled, and refuse to go on while a requested rental has no lease id, since the service may still bill it.
async function sweep(config, recordPath, record) {
  let ok = true;
  for (const entry of record.leases) {
    if (entry.state === 'active') {
      entry.end ??= 'recovered';
      if (!(await release(config, entry))) ok = false;
      writeRecord(recordPath, record);
    }
    if (entry.state === 'released' && entry.call !== null && entry.settle !== 'Settled') await settle(config, recordPath, record, entry);
    if (entry.state === 'requested') {
      console.error(`lease: a rental requested at ${entry.requested_at} has no lease id and may still be billing; release it at the rental service before renting again`);
      ok = false;
    }
  }
  return ok;
}

// Whether the group `pgid` still has a process that can run. ESRCH proves the group is gone. A zombie no longer runs,
// and where nothing reaps orphans it stays in the group forever, so it does not count. When the members cannot be
// read, the group counts as running.
function groupRunning(pgid) {
  try { process.kill(-pgid, 0); } catch (error) { if (error.code === 'ESRCH') return false; }
  if (existsSync('/proc/self/stat')) {
    for (const pid of readdirSync('/proc').filter(name => /^\d+$/.test(name))) {
      let stat;
      try { stat = readFileSync(`/proc/${pid}/stat`, 'utf8'); } catch { continue; }
      const [state, , pgrp] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      if (Number(pgrp) === pgid && !['Z', 'X', 'x'].includes(state)) return true;
    }
    return false;
  }
  // `ps -g` means the session on Linux and is ignored on some BSDs, so the group is filtered here.
  const ps = spawnSync('ps', ['-A', '-o', 'pgid=', '-o', 'stat='], { encoding: 'utf8' });
  if (ps.status !== 0) return true;
  return ps.stdout.split('\n').some(line => {
    const [pgrp, state = ''] = line.trim().split(/\s+/);
    return Number(pgrp) === pgid && !state.startsWith('Z');
  });
}

async function groupEnded(pgid, ms) {
  const end = Date.now() + ms;
  while (groupRunning(pgid)) {
    if (Date.now() > end) return false;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  return true;
}

// Ends every process the command started, not only its first one: a process that ignores SIGTERM is killed after
// the grace time. True once no process of the group can run; false when one still runs after SIGKILL, so the
// caller releases the rental instead of holding it while it waits.
async function endGroup(pgid) {
  const kill = signal => { try { process.kill(-pgid, signal); } catch { /* the group is gone */ } };
  if (!groupRunning(pgid)) return true;
  kill('SIGTERM');
  if (await groupEnded(pgid, GRACE_MS)) return true;
  kill('SIGKILL');
  return groupEnded(pgid, KILL_WAIT_MS);
}

async function main(argv) {
  const { values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: {
    config: { type: 'string' }, record: { type: 'string' }, 'release-only': { type: 'boolean' },
  } });
  if (!values.config || !values.record || (!values['release-only'] && positionals.length === 0)) {
    console.error(usage);
    return 1;
  }
  const config = readConfig(values.config);
  // One lock per record, whichever path names it: the folder is resolved through links.
  const recordPath = join(realpathSync(dirname(resolve(values.record))), basename(values.record));
  const lockPath = `${recordPath}.lock`;
  const refused = lock(lockPath);
  if (refused !== null) {
    console.error(`lease: ${refused}`);
    return 3;
  }
  try {
    return await locked(config, recordPath, values['release-only'], positionals);
  } finally {
    unlinkMine(lockPath);
  }
}

async function locked(config, recordPath, releaseOnly, positionals) {
  let stopping = null;
  let child = null;
  let ending = null;
  const endChild = () => (ending ??= child.pid === undefined ? Promise.resolve(true) : endGroup(child.pid));
  // A signal never cuts a sweep or a release short: the run stops at the next step and frees the lock.
  const onSignal = signal => {
    stopping ??= signal;
    if (child) endChild();
  };
  process.on('SIGTERM', onSignal);
  process.on('SIGINT', onSignal);
  process.on('SIGHUP', onSignal);

  const record = readRecord(recordPath);
  if (!(await sweep(config, recordPath, record))) return 3;
  if (stopping !== null) return 143;
  if (releaseOnly) return 0;

  const units = Math.ceil(config.max_minutes);
  const ask = parsed(await call(config.gate, { phase: 'ask', tool: config.tool, units }));
  if (ask?.status !== 'Started') {
    console.error(`lease: the spend gate answered ${ask ? ask.status : 'nothing'}; no GPU was rented`);
    return 2;
  }
  if (stopping !== null) return 143;

  // A request is on record before the rental exists, so a kill mid-rent leaves a visible trace.
  const entry = { lease: null, state: 'requested', requested_at: new Date().toISOString(), call: ask.call ?? null };
  record.leases.push(entry);
  writeRecord(recordPath, record);
  const rented = parsed(await call(config.rental.rent, { gpu: config.gpu }));
  if (typeof rented?.lease !== 'string' || rented.lease === '') {
    // Only the service's own refusal proves nothing was rented. A rent command that failed, died or answered
    // without a lease id may have rented anyway, so the request stays and blocks the next run until it is resolved.
    const refused = rented?.refused === true;
    if (refused) entry.state = 'not-rented';
    writeRecord(recordPath, record);
    console.error(refused ? 'lease: the rental service refused the rental' : 'lease: the rental service gave no lease id; check the service for a rental to release');
    return 1;
  }
  Object.assign(entry, { lease: rented.lease, state: 'active', rented_at: new Date().toISOString() });
  writeRecord(recordPath, record);

  let end = 'stopped';
  let code = 143;
  if (stopping === null) {
    child = spawn(positionals[0], positionals.slice(1), {
      stdio: 'inherit', detached: true, env: { ...process.env, LEASE_ID: entry.lease },
    });
    const overTime = setTimeout(() => { end = 'over-time'; endChild(); }, config.max_minutes * 60_000);
    const exit = await new Promise(resolve => {
      child.on('error', () => resolve(127));
      child.on('exit', (c, signal) => resolve(c ?? 128 + constants.signals[signal]));
    });
    clearTimeout(overTime);
    // The first process can exit while others it started still run; none may outlive the rental.
    if (!(await endChild())) {
      entry.left_running = true;
      console.error(`lease: a process the command started still runs ${KILL_WAIT_MS / 1000}s after SIGKILL; the rental is released anyway`);
    }
    if (stopping !== null) [end, code] = ['stopped', 143];
    else if (end === 'over-time') code = 124;
    else [end, code] = exit === 0 ? ['done', 0] : ['failed', exit];
  }
  entry.end = end;
  entry.exit_code = code;
  const released = await release(config, entry);
  writeRecord(recordPath, record);
  if (released && entry.call !== null) await settle(config, recordPath, record, entry);
  return released && !entry.left_running ? code : 3;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then(
    code => process.exit(code),
    error => { console.error(`lease: ${error.message}`); process.exit(1); },
  );
}
