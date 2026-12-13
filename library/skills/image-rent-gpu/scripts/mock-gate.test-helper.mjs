// A stand-in spend gate for the tests: it logs each request and answers MOCK_GATE_ASK (default Started) to an ask.
// MOCK_GATE_SETTLE=fail makes a settle request fail.
import { appendFileSync, readFileSync } from 'node:fs';

const request = JSON.parse(readFileSync(0, 'utf8'));
appendFileSync(process.env.MOCK_GATE_LOG, `${JSON.stringify(request)}\n`);
if (request.phase === 'settle' && process.env.MOCK_GATE_SETTLE === 'fail') process.exit(1);
const status = request.phase === 'ask' ? (process.env.MOCK_GATE_ASK ?? 'Started') : 'Settled';
console.log(JSON.stringify({ status, call: 'call-1' }));
