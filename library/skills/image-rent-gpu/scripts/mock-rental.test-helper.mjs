// A stand-in rental service for the tests: its ledger file is the service's own view of every lease.
// Usage: node mock-rental.test-helper.mjs rent|release|status [lease]
// MOCK_LEDGER the ledger file; MOCK_STUCK_RELEASES how many release calls do nothing;
// MOCK_COST the cost in micro units a released lease reports, or "none" for a service that reports none;
// MOCK_RENT "refuse" to answer that nothing was rented, "fail" to exit 1 without renting or answering,
// "crash" to rent and die before answering, "garbled" to rent but answer without a lease id;
// MOCK_WATCH_PID a file holding a pid whose liveness each release records in the ledger.
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';

const path = process.env.MOCK_LEDGER;
const ledger = existsSync(path) ? JSON.parse(readFileSync(path, 'utf8')) : { next: 1, stuck: 0, leases: {} };
const save = () => { writeFileSync(`${path}.tmp`, JSON.stringify(ledger)); renameSync(`${path}.tmp`, path); };
const [verb, id] = process.argv.slice(2);

if (verb === 'rent') {
  const { gpu } = JSON.parse(readFileSync(0, 'utf8'));
  if (process.env.MOCK_RENT === 'refuse') {
    console.log(JSON.stringify({ refused: true }));
    process.exit(0);
  }
  if (process.env.MOCK_RENT === 'fail') process.exit(1);
  const lease = `lease-${ledger.next++}`;
  ledger.leases[lease] = { state: 'active', gpu };
  save();
  if (process.env.MOCK_RENT === 'crash') process.kill(process.pid, 'SIGKILL');
  console.log(process.env.MOCK_RENT === 'garbled' ? 'ok' : JSON.stringify({ lease }));
} else if (verb === 'release') {
  if (ledger.stuck < Number(process.env.MOCK_STUCK_RELEASES ?? 0)) ledger.stuck++;
  else if (ledger.leases[id]) {
    ledger.leases[id].state = 'released';
    if (process.env.MOCK_WATCH_PID) {
      const pid = Number(readFileSync(process.env.MOCK_WATCH_PID, 'utf8'));
      // A zombie no longer runs, and where nothing reaps orphans it stays, so it counts as gone.
      const stat = spawnSync('ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' }).stdout.trim();
      ledger.leases[id].watched_alive = stat !== '' && !stat.startsWith('Z');
    }
  }
  save();
} else if (verb === 'status') {
  const state = ledger.leases[id]?.state ?? 'unknown';
  const cost = process.env.MOCK_COST ?? '1500000';
  console.log(JSON.stringify(state === 'released' && cost !== 'none' ? { state, cost_micros: Number(cost) } : { state }));
} else process.exit(1);
