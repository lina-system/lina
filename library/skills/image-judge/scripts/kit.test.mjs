// The image kit end to end with only its sample config, offline: a stand-in rental service and spend gate answer
// to the command names the sample config uses.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const rentGpu = join(here, '../../image-rent-gpu/scripts');
const SAMPLE = join(here, '../../../kits/image/config.sample.yaml');

test('a run with the sample config rents, makes images, is judged, passes the rerun check and leaves no rental', t => {
  const dir = mkdtempSync(join(tmpdir(), 'image-kit-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const bin = join(dir, 'bin');
  const run = join(dir, 'run');
  mkdirSync(bin);
  mkdirSync(run);
  for (const [name, helper] of [['rental-cli', 'mock-rental.test-helper.mjs'], ['spend-gate', 'mock-gate.test-helper.mjs']]) {
    writeFileSync(join(bin, name), `#!/bin/sh\nexec "${process.execPath}" "${join(rentGpu, helper)}" "$@"\n`);
    chmodSync(join(bin, name), 0o755);
  }
  const env = { ...process.env, PATH: `${bin}${delimiter}${process.env.PATH}`, MOCK_LEDGER: join(dir, 'ledger.json'), MOCK_GATE_LOG: join(dir, 'gate.jsonl') };
  const node = (args, opts = {}) => spawnSync(process.execPath, args, { cwd: run, env, encoding: 'utf8', ...opts });
  const config = JSON.parse(readFileSync(SAMPLE, 'utf8'));

  const generate = 'const fs = require("fs"); fs.writeFileSync("one.png", "image one for " + process.env.LEASE_ID); fs.writeFileSync("two.png", "image two");';
  assert.equal(node([join(rentGpu, 'lease.mjs'), '--config', SAMPLE, '--record', 'rental.json', '--', process.execPath, '-e', generate]).status, 0);
  assert.equal(node([join(here, 'check.mjs'), 'files', '.', 'one.png', 'two.png']).status, 0);
  writeFileSync(join(run, 'brief.md'), 'two pictures of a quiet harbour at dawn\n');
  const [first, second, third] = config.judging.judges;
  for (const [judge, image, score] of [[first, 'one.png', '8'], [second, 'one.png', '7'], [third, 'one.png', '9'], [first, 'two.png', '6'], [second, 'two.png', null], [third, 'two.png', '5']]) {
    const answer = score === null ? ['--no-answer'] : ['--score', score];
    assert.equal(node([join(here, 'vote.mjs'), 'record', '--votes', 'votes.jsonl', '--brief', 'brief.md', '--judge', judge, '--image', image, ...answer]).status, 0);
  }
  assert.equal(node([join(here, 'vote.mjs'), 'tally', '--votes', 'votes.jsonl', '--config', SAMPLE, '--files', 'files.json', '--out', 'vote.json']).status, 0);

  const rerun = node([join(here, 'check.mjs')]);
  assert.equal(rerun.status, 0, rerun.stdout);
  const result = JSON.parse(rerun.stdout);
  assert.deepEqual(result.proven, { files: 2, rentals: 1 });
  assert.deepEqual(result.judged, { passed: ['one.png'], failed: ['two.png'] });

  const ledger = JSON.parse(readFileSync(env.MOCK_LEDGER, 'utf8')).leases;
  const record = JSON.parse(readFileSync(join(run, 'rental.json'), 'utf8')).leases;
  assert.deepEqual(Object.keys(ledger), record.map(l => l.lease));
  assert.deepEqual(Object.values(ledger).map(l => l.state), ['released']);
  const [ask] = readFileSync(env.MOCK_GATE_LOG, 'utf8').trim().split('\n').map(line => JSON.parse(line));
  assert.deepEqual(ask, { phase: 'ask', tool: config.tool, units: config.max_minutes });
});
