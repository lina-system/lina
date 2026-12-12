#!/usr/bin/env node
// Check a research report's sources file: each source opens, each quoted value is in its source,
// and each computed value matches its recomputation.
// Usage: node check.mjs <sources.json> [--timeout-ms <n>]
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 invalid input or usage.
import { readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const TIMESTAMP = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:\d{2})$/;
const NUMBER = /^[+-]?\d+(\.\d+)?$/;
const NAME = /^[A-Za-z_]\w*$/;
const TEXT_TYPES = /^(text\/(plain|markdown|csv)|application\/json)$/;
const HTML_TYPES = /^(text\/html|application\/xhtml\+xml)$/;
const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0' };

const normalize = (text) => text.normalize('NFKC').replace(/\s+/g, ' ').trim();

function validDate(text) {
  const m = DATE.exec(text);
  // The store keeps these as PostgreSQL dates, which have no year zero.
  if (!m || m[1] === '0000') return false;
  const d = new Date(0);
  d.setUTCFullYear(+m[1], +m[2] - 1, +m[3]);
  return d.getUTCFullYear() === +m[1] && d.getUTCMonth() === +m[2] - 1 && d.getUTCDate() === +m[3];
}

function numberOf(value) {
  const plain = value.replace(/[,\s]/g, '').replace(/\u2212/g, '-').replace(/%$/, '');
  return NUMBER.test(plain) ? Number(plain) : null;
}

// Parse the sources file into the shape check() trusts. Returns { input } or { problems }.
function parse(raw) {
  const problems = [];
  const fail = (where, what) => problems.push(`${where}: ${what}`);
  if (!raw || typeof raw !== 'object' || !Array.isArray(raw.sources) || !Array.isArray(raw.claims)) {
    return { problems: ['the file must be an object with a "sources" list and a "claims" list'] };
  }
  const sources = new Map();
  raw.sources.forEach((s, i) => {
    const where = `sources[${i}]`;
    if (typeof s?.id !== 'string' || !s.id) return fail(where, 'needs an "id"');
    if (sources.has(s.id)) return fail(where, `the id "${s.id}" is used twice`);
    let url;
    try { url = new URL(s.url); } catch { return fail(s.id, 'needs a "url" that parses'); }
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return fail(s.id, 'the url must be http or https');
    const title = typeof s.title === 'string' ? s.title.trim() : '';
    if (!title) fail(s.id, 'needs a "title", the name of the document');
    else if ([url.origin, url.host, url.hostname, url.href].includes(title.replace(/\/$/, ''))) {
      fail(s.id, 'the title is the address of the site, not the name of the document');
    }
    const published = s.published_on ?? null;
    if (published !== null && !(typeof published === 'string' && validDate(published))) {
      fail(s.id, '"published_on" is a date YYYY-MM-DD, or null when unknown');
    }
    const start = s.period_start ?? null, end = s.period_end ?? null;
    if ((start === null) !== (end === null)) fail(s.id, '"period_start" and "period_end" are both given or both null');
    else if (start !== null) {
      if (!validDate(start) || !validDate(end)) fail(s.id, 'the period ends are dates YYYY-MM-DD');
      else if (start > end) fail(s.id, '"period_start" is after "period_end"');
    }
    if (typeof s.read_at !== 'string' || !TIMESTAMP.test(s.read_at) || Number.isNaN(Date.parse(s.read_at))) {
      fail(s.id, '"read_at" is a timestamp with its offset, such as 2026-12-10T09:30:00+09:00');
    }
    sources.set(s.id, { id: s.id, url: url.href });
  });
  const claims = [];
  const claimIds = new Set();
  raw.claims.forEach((c, i) => {
    if (typeof c?.id !== 'string' || !c.id) return fail(`claims[${i}]`, 'needs an "id"');
    const where = c.id;
    if (claimIds.has(where)) return fail(`claims[${i}]`, `the id "${where}" is used twice`);
    claimIds.add(c.id);
    const evidence = c.evidence ?? [];
    if (!Array.isArray(evidence)) return fail(where, '"evidence" is a list');
    const names = new Map();
    const items = evidence.map((e, j) => {
      const at = `${where}.evidence[${j}]`;
      if (!sources.has(e?.source)) fail(at, `names the source "${e?.source}", which is not in "sources"`);
      const quote = typeof e?.quote === 'string' ? normalize(e.quote) : '';
      const value = typeof e?.value === 'string' ? normalize(e.value) : '';
      if (!quote) fail(at, 'needs a "quote", the passage as the source has it');
      if (!value) fail(at, 'needs a "value", the part of the quote the claim rests on');
      else if (quote && !quote.includes(value)) fail(at, 'the value is not inside its quote');
      if (e?.name !== undefined) {
        if (typeof e.name !== 'string' || !NAME.test(e.name)) fail(at, '"name" is a word a calculation can use');
        else if (names.has(e.name)) fail(at, `the name "${e.name}" is used twice in this claim`);
        else names.set(e.name, numberOf(value));
      }
      return { source: e?.source, quote, value };
    });
    let calc = null;
    if (c.calc !== undefined) {
      const { expr, digits } = c.calc ?? {};
      const claimed = typeof c.value === 'string' ? numberOf(c.value) : null;
      if (claimed === null) fail(where, 'a claim with "calc" needs a "value", the number it states');
      if (!Number.isInteger(digits) || digits < 0 || digits > 12) fail(where, '"calc.digits" is the decimal places the value is stated to');
      for (const [name, n] of names) if (n === null) fail(where, `the value named "${name}" is not a number`);
      let tree = null;
      try { tree = parseExpression(String(expr ?? ''), new Set(names.keys())); } catch (err) { fail(where, `"calc.expr": ${err.message}`); }
      calc = { tree, digits, claimed, vars: names };
    }
    claims.push({ id: c.id, evidence: items, calc });
  });
  return problems.length ? { problems } : { input: { sources: [...sources.values()], claims } };
}

// Arithmetic over named evidence values: numbers, names, + - * / and parentheses.
function parseExpression(text, names) {
  const tokens = text.match(/\d+(\.\d+)?|[A-Za-z_]\w*|[-+*/()]|\S/g) ?? [];
  let at = 0;
  const peek = () => tokens[at];
  const take = () => tokens[at++];
  const sum = () => {
    let node = product();
    while (peek() === '+' || peek() === '-') node = { op: take(), a: node, b: product() };
    return node;
  };
  const product = () => {
    let node = unary();
    while (peek() === '*' || peek() === '/') node = { op: take(), a: node, b: unary() };
    return node;
  };
  const unary = () => (peek() === '-' ? (take(), { op: 'neg', a: unary() }) : atom());
  const atom = () => {
    const t = take();
    if (t === undefined) throw new Error('ends too early');
    if (t === '(') {
      const node = sum();
      if (take() !== ')') throw new Error('a parenthesis is not closed');
      return node;
    }
    if (NUMBER.test(t)) return { num: Number(t) };
    if (NAME.test(t)) {
      if (!names.has(t)) throw new Error(`"${t}" names no evidence of this claim`);
      return { name: t };
    }
    throw new Error(`"${t}" is not allowed`);
  };
  const tree = sum();
  if (at !== tokens.length) throw new Error(`"${peek()}" is not allowed here`);
  return tree;
}

function evaluate(node, vars) {
  if ('num' in node) return node.num;
  if ('name' in node) return vars.get(node.name);
  const a = evaluate(node.a, vars);
  if (node.op === 'neg') return -a;
  const b = evaluate(node.b, vars);
  return node.op === '+' ? a + b : node.op === '-' ? a - b : node.op === '*' ? a * b : a / b;
}

function decode(html) {
  return html
    .replace(/<(script|style)\b[^>]*>[\s\S]*?<\/\1\s*>/gi, ' ')
    .replace(/<!--[\s\S]*?-->/g, ' ')
    .replace(/<[^>]*>/g, ' ')
    .replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, ref) => {
      if (ref[0] !== '#') return ENTITIES[ref.toLowerCase()] ?? whole;
      const code = ref[1] === 'x' || ref[1] === 'X' ? parseInt(ref.slice(2), 16) : parseInt(ref.slice(1), 10);
      return code <= 0x10ffff ? String.fromCodePoint(code) : whole;
    });
}

// Open one source and return its text, or why it did not open.
async function open(url, fetchImpl, timeoutMs) {
  let response;
  try {
    response = await fetchImpl(url, { redirect: 'follow', signal: AbortSignal.timeout(timeoutMs) });
  } catch (err) {
    return { opens: false, reason: `did not open: ${err.cause?.code ?? err.name}` };
  }
  if (!response.ok) return { opens: false, status: response.status, reason: `HTTP ${response.status}` };
  const type = (response.headers.get('content-type') ?? 'text/plain').split(';')[0].trim().toLowerCase();
  const body = await response.text();
  if (HTML_TYPES.test(type)) return { opens: true, status: response.status, text: normalize(decode(body)) };
  if (TEXT_TYPES.test(type)) return { opens: true, status: response.status, text: normalize(body) };
  return { opens: false, status: response.status, reason: `cannot read ${type}` };
}

// Judge a parsed sources file. Every claim must carry evidence that is found; a claim with none is unverified.
async function check(input, { fetch: fetchImpl = fetch, timeoutMs = 20000 } = {}) {
  const opened = new Map(
    await Promise.all(input.sources.map(async (s) => [s.id, await open(s.url, fetchImpl, timeoutMs)])),
  );
  const sources = input.sources.map((s) => {
    const { text, ...rest } = opened.get(s.id);
    return { id: s.id, url: s.url, ...rest };
  });
  const claims = input.claims.map((c) => {
    const evidence = c.evidence.map((e) => {
      const source = opened.get(e.source);
      if (!source.opens) return { source: e.source, value: e.value, found: false, reason: 'the source did not open' };
      const start = source.text.indexOf(e.quote);
      if (start < 0) return { source: e.source, value: e.value, found: false, reason: 'the quote is not in the source' };
      const from = start + e.quote.indexOf(e.value);
      return { source: e.source, value: e.value, found: true, span: [from, from + e.value.length] };
    });
    const out = { id: c.id, verdict: 'verified', evidence };
    if (c.calc) {
      const computed = evaluate(c.calc.tree, c.calc.vars);
      const matches = Math.abs(computed - c.calc.claimed) <= 0.5 * 10 ** -c.calc.digits + 1e-9;
      out.calc = { claimed: c.calc.claimed, computed: Number.isFinite(computed) ? computed : null, matches };
    }
    if (!evidence.length) out.verdict = 'unverified';
    else if (evidence.some((e) => !e.found) || out.calc?.matches === false) out.verdict = 'failed';
    return out;
  });
  const result = claims.every((c) => c.verdict === 'verified') ? 'passed' : 'failed';
  return { result, sources, claims };
}

async function main(argv) {
  const invalid = (problems) => {
    process.stdout.write(`${JSON.stringify({ result: 'invalid', problems }, null, 2)}\n`);
    return 2;
  };
  let args;
  try {
    args = parseArgs({ args: argv, allowPositionals: true, options: { 'timeout-ms': { type: 'string' } } });
  } catch (err) {
    return invalid([err.message]);
  }
  const timeoutMs = Number(args.values['timeout-ms'] ?? 20000);
  if (args.positionals.length !== 1 || !Number.isInteger(timeoutMs) || timeoutMs <= 0) {
    return invalid(['usage: node check.mjs <sources.json> [--timeout-ms <n>]']);
  }
  let raw;
  try {
    raw = JSON.parse(readFileSync(args.positionals[0], 'utf8'));
  } catch (err) {
    return invalid([`cannot read ${args.positionals[0]}: ${err.message}`]);
  }
  const parsed = parse(raw);
  if (parsed.problems) return invalid(parsed.problems);
  const result = await check(parsed.input, { timeoutMs });
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return result.result === 'passed' ? 0 : 1;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  process.exitCode = await main(process.argv.slice(2));
}
