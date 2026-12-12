// A stand-in spend gate for the tests: it logs each request and answers MOCK_GATE_ASK (default Started) to an ask.
import { appendFileSync, readFileSync } from 'node:fs';

const request = JSON.parse(readFileSync(0, 'utf8'));
appendFileSync(process.env.MOCK_GATE_LOG, `${JSON.stringify(request)}\n`);
const status = request.phase === 'ask' ? (process.env.MOCK_GATE_ASK ?? 'Started') : 'Settled';
console.log(JSON.stringify({ status, call: 'call-1' }));
