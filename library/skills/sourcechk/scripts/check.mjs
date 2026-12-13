#!/usr/bin/env node
// Check a research report's sources file: each source opens, each quoted value is in its source,
// and each computed value matches its recomputation.
// Usage: from the result folder, node check.mjs (it reads ./sources.json and takes no arguments).
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 invalid input or usage.
import { readFileSync, realpathSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const TIMESTAMP = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:\d{2})$/;
const NUMBER = /^[+-]?\d+(\.\d+)?$/;
const NAME = /^[A-Za-z_]\w*$/;
const TEXT_TYPES = /^(text\/(plain|markdown|csv)|application\/json)$/;
const HTML_TYPES = /^(text\/html|application\/xhtml\+xml)$/;
const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0' };

const normalize = (text) => text.normalize('NFKC').replace(/\s+/g, ' ').trim();

function validDate(text) {
  if (typeof text !== 'string') return false;
  const m = DATE.exec(text);
  // The store keeps these as PostgreSQL dates, which have no year zero.
  if (!m || m[1] === '0000') return false;
  const d = new Date(0);
  d.setUTCFullYear(+m[1], +m[2] - 1, +m[3]);
  return d.getUTCFullYear() === +m[1] && d.getUTCMonth() === +m[2] - 1 && d.getUTCDate() === +m[3];
}

function numberOf(value) {
  const plain = value.replace(/[,\s]/g, '').replace(/\u2212/g, '-').replace(/%$/, '');
  if (!NUMBER.test(plain)) return null;
  const n = Number(plain);
  return Number.isFinite(n) ? n : null;
}

// Parse the sources file into the shape check() trusts. Returns { input } or { problems }.
function parse(raw) {
  const problems = [];
  const fail = (where, what) => problems.push(`${where}: ${what}`);
  if (!raw || typeof raw !== 'object' || Array.isArray(raw) || !Array.isArray(raw.sources) || !Array.isArray(raw.claims)) {
    return { problems: ['the file must be an object with a "sources" list and a "claims" list'] };
  }
  const sources = new Map();
  raw.sources.forEach((s, i) => {
    const where = `sources[${i}]`;
    if (typeof s?.id !== 'string' || !s.id) return fail(where, 'needs an "id"');
    if (sources.has(s.id)) return fail(where, `the id "${s.id}" is used twice`);
    if (typeof s.url !== 'string' || !URL.canParse(s.url)) return fail(s.id, 'needs a "url" that parses');
    const url = new URL(s.url);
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
    // Date.parse rolls 2026-02-30 over to March, so the day is checked on its own.
    if (typeof s.read_at !== 'string' || !TIMESTAMP.test(s.read_at) || !validDate(s.read_at.slice(0, 10)) || Number.isNaN(Date.parse(s.read_at))) {
      fail(s.id, '"read_at" is a timestamp with its offset, such as 2026-12-10T09:30:00+09:00');
    }
    sources.set(s.id, { id: s.id, url: url.href });
  });
  if (!raw.claims.length) fail('claims', 'lists no claim, so there is nothing to check');
  const claims = [];
  const claimIds = new Set();
  raw.claims.forEach((c, i) => {
    if (typeof c?.id !== 'string' || !c.id) return fail(`claims[${i}]`, 'needs an "id"');
    const where = c.id;
    if (claimIds.has(where)) return fail(`claims[${i}]`, `the id "${where}" is used twice`);
    claimIds.add(c.id);
    const evidence = c.evidence === undefined ? [] : c.evidence;
    if (!Array.isArray(evidence)) return fail(where, '"evidence" is a list');
    const names = new Map();
    const items = evidence.map((e, j) => {
      const at = `${where}.evidence[${j}]`;
      if (!sources.has(e?.source)) {
        fail(at, `names the source ${JSON.stringify(e?.source) ?? 'nothing'}, which is not in "sources"`);
      }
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
    if (c.calc !== undefined && (!c.calc || typeof c.calc !== 'object' || Array.isArray(c.calc))) {
      fail(where, '"calc" is an object with "expr" and "digits"');
    } else if (c.calc !== undefined) {
      const { expr, digits } = c.calc;
      const claimed = typeof c.value === 'string' ? numberOf(c.value) : null;
      if (claimed === null) fail(where, 'a claim with "calc" needs a "value", the number it states');
      if (!Number.isInteger(digits) || digits < 0 || digits > 12) fail(where, '"calc.digits" is the decimal places the value is stated to');
      for (const [name, n] of names) if (n === null) fail(where, `the value named "${name}" is not a number`);
      let computed = null;
      try {
        if (typeof expr !== 'string') throw new Error('is the arithmetic as text');
        computed = evaluate(parseExpression(expr, new Set(names.keys())), names);
      } catch (err) {
        fail(where, `"calc.expr": ${err.message}`);
      }
      if (computed !== null && !Number.isFinite(computed)) fail(where, '"calc.expr" gives no finite number, such as a division by zero');
      calc = { computed, digits, claimed };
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

// A script, style, comment or tag left open at the end of the page runs to the end, as a browser reads it.
function decode(html) {
  return html
    .replace(/<(script|style)\b[^>]*>[\s\S]*?(?:<\/\1\s*>|$)/gi, ' ')
    .replace(/<!--[\s\S]*?(?:-->|$)/g, ' ')
    .replace(/<[^>]*(?:>|$)/g, ' ')
    .replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, ref) => {
      if (ref[0] !== '#') return ENTITIES[ref.toLowerCase()] ?? whole;
      const code = ref[1] === 'x' || ref[1] === 'X' ? parseInt(ref.slice(2), 16) : parseInt(ref.slice(1), 10);
      return code <= 0x10ffff ? String.fromCodePoint(code) : whole;
    });
}

// The permission side judges the first address and each redirect on its own and returns the final
// outcome; this script hands it the address and opens nothing itself.
async function open(url, read) {
  let got;
  try { got = await read(url); } catch (err) { got = { outcome: 'failed', reason: err.message }; }
  const hops = Array.isArray(got?.hops) ? got.hops : [];
  if (got?.outcome === 'read' && typeof got.body === 'string') {
    const type = (typeof got.type === 'string' ? got.type : 'text/plain').split(';')[0].trim().toLowerCase();
    if (HTML_TYPES.test(type)) return { opens: true, text: normalize(decode(got.body)), hops };
    if (TEXT_TYPES.test(type)) return { opens: true, text: normalize(got.body), hops };
    return { opens: false, reason: `cannot read ${type}`, hops };
  }
  if (got?.outcome === 'deny') return { opens: false, reason: 'reading this address is not approved', hops };
  if (got?.outcome === 'failed') return { opens: false, reason: `did not open: ${typeof got.reason === 'string' ? got.reason : 'no reason given'}`, hops };
  return { opens: false, reason: 'no answer on whether this address may be read', hops };
}

// Judge a parsed sources file. Every claim must carry evidence that is found; a claim with none is unverified.
async function check(input, read) {
  const opened = new Map();
  for (const s of input.sources) opened.set(s.id, await open(s.url, read));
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
      const { claimed, computed, digits } = c.calc;
      // Stated to `digits` places, the value stands for half a unit of the last place either way. The float
      // allowance only covers representation error and stays far below that half unit at every precision.
      const half = 0.5 * 10 ** -digits;
      const eps = Math.min(half * 1e-2, 64 * Number.EPSILON * Math.max(1, Math.abs(computed), Math.abs(claimed)));
      out.calc = { claimed, computed, matches: Math.abs(computed - claimed) <= half + eps };
    }
    if (!evidence.length) out.verdict = 'unverified';
    else if (evidence.some((e) => !e.found) || out.calc?.matches === false) out.verdict = 'failed';
    return out;
  });
  const result = claims.every((c) => c.verdict === 'verified') ? 'passed' : 'failed';
  return { result, sources, claims };
}

// The run has no approved read path of its own, and the sources file grants none: until the core
// gives one, every address is refused before any request.
export const NO_APPROVED_READ = async () => ({ outcome: 'deny' });

// `read(url)` resolves to { outcome: 'read', type, body, hops } or { outcome: 'deny' | 'unknown' | 'failed', reason, hops }.
export async function main(argv, { cwd, read }) {
  const invalid = (problems) => ({ code: 2, out: { result: 'invalid', problems } });
  if (argv.length) return invalid(['usage: node check.mjs, run from the result folder that holds sources.json']);
  let raw;
  try {
    raw = JSON.parse(readFileSync(join(cwd, 'sources.json'), 'utf8'));
  } catch (err) {
    return invalid([`cannot read sources.json: ${err.message}`]);
  }
  const parsed = parse(raw);
  if (parsed.problems) return invalid(parsed.problems);
  const out = await check(parsed.input, read);
  return { code: out.result === 'passed' ? 0 : 1, out };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = await main(process.argv.slice(2), { cwd: process.cwd(), read: NO_APPROVED_READ });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
