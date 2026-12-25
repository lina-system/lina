#!/usr/bin/env node
// Check a research report against its sources file: the report lists each source with its three times, each source
// opens, each quoted value is in its source, and each computed value matches its recomputation.
// Usage: from the result folder, node check.mjs (it reads ./sources.json and ./report.md and takes no arguments).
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
// Maps, not objects: a name read from the page must never reach Object.prototype (&constructor;, <constructor>).
// The HTML 4 named entities with apos and the uppercase AMP, LT, GT, QUOT, COPY and REG, as name:hex code point.
// Names are case-sensitive (Delta is not delta); a name not here stays as written.
const ENTITIES = new Map([
  'quot:22 QUOT:22 amp:26 AMP:26 apos:27 lt:3c LT:3c gt:3e GT:3e nbsp:a0 iexcl:a1 cent:a2 pound:a3 curren:a4',
  'yen:a5 brvbar:a6 sect:a7 uml:a8 copy:a9 COPY:a9 ordf:aa laquo:ab not:ac shy:ad reg:ae REG:ae macr:af deg:b0',
  'plusmn:b1 sup2:b2 sup3:b3 acute:b4 micro:b5 para:b6 middot:b7 cedil:b8 sup1:b9 ordm:ba raquo:bb frac14:bc',
  'frac12:bd frac34:be iquest:bf Agrave:c0 Aacute:c1 Acirc:c2 Atilde:c3 Auml:c4 Aring:c5 AElig:c6 Ccedil:c7',
  'Egrave:c8 Eacute:c9 Ecirc:ca Euml:cb Igrave:cc Iacute:cd Icirc:ce Iuml:cf ETH:d0 Ntilde:d1 Ograve:d2',
  'Oacute:d3 Ocirc:d4 Otilde:d5 Ouml:d6 times:d7 Oslash:d8 Ugrave:d9 Uacute:da Ucirc:db Uuml:dc Yacute:dd',
  'THORN:de szlig:df agrave:e0 aacute:e1 acirc:e2 atilde:e3 auml:e4 aring:e5 aelig:e6 ccedil:e7 egrave:e8',
  'eacute:e9 ecirc:ea euml:eb igrave:ec iacute:ed icirc:ee iuml:ef eth:f0 ntilde:f1 ograve:f2 oacute:f3',
  'ocirc:f4 otilde:f5 ouml:f6 divide:f7 oslash:f8 ugrave:f9 uacute:fa ucirc:fb uuml:fc yacute:fd thorn:fe',
  'yuml:ff OElig:152 oelig:153 Scaron:160 scaron:161 Yuml:178 fnof:192 circ:2c6 tilde:2dc Alpha:391 Beta:392',
  'Gamma:393 Delta:394 Epsilon:395 Zeta:396 Eta:397 Theta:398 Iota:399 Kappa:39a Lambda:39b Mu:39c Nu:39d',
  'Xi:39e Omicron:39f Pi:3a0 Rho:3a1 Sigma:3a3 Tau:3a4 Upsilon:3a5 Phi:3a6 Chi:3a7 Psi:3a8 Omega:3a9 alpha:3b1',
  'beta:3b2 gamma:3b3 delta:3b4 epsilon:3b5 zeta:3b6 eta:3b7 theta:3b8 iota:3b9 kappa:3ba lambda:3bb mu:3bc',
  'nu:3bd xi:3be omicron:3bf pi:3c0 rho:3c1 sigmaf:3c2 sigma:3c3 tau:3c4 upsilon:3c5 phi:3c6 chi:3c7 psi:3c8',
  'omega:3c9 thetasym:3d1 upsih:3d2 piv:3d6 ensp:2002 emsp:2003 thinsp:2009 zwnj:200c zwj:200d lrm:200e',
  'rlm:200f ndash:2013 mdash:2014 lsquo:2018 rsquo:2019 sbquo:201a ldquo:201c rdquo:201d bdquo:201e dagger:2020',
  'Dagger:2021 bull:2022 hellip:2026 permil:2030 prime:2032 Prime:2033 lsaquo:2039 rsaquo:203a oline:203e',
  'frasl:2044 euro:20ac image:2111 weierp:2118 real:211c trade:2122 alefsym:2135 larr:2190 uarr:2191 rarr:2192',
  'darr:2193 harr:2194 crarr:21b5 lArr:21d0 uArr:21d1 rArr:21d2 dArr:21d3 hArr:21d4 forall:2200 part:2202',
  'exist:2203 empty:2205 nabla:2207 isin:2208 notin:2209 ni:220b prod:220f sum:2211 minus:2212 lowast:2217',
  'radic:221a prop:221d infin:221e ang:2220 and:2227 or:2228 cap:2229 cup:222a int:222b there4:2234 sim:223c',
  'cong:2245 asymp:2248 ne:2260 equiv:2261 le:2264 ge:2265 sub:2282 sup:2283 nsub:2284 sube:2286 supe:2287',
  'oplus:2295 otimes:2297 perp:22a5 sdot:22c5 lceil:2308 rceil:2309 lfloor:230a rfloor:230b lang:2329 rang:232a',
  'loz:25ca spades:2660 clubs:2663 hearts:2665 diams:2666',
].join(' ').split(' ').map((pair) => {
  const [name, hex] = pair.split(':');
  return [name, String.fromCodePoint(parseInt(hex, 16))];
}));

// NFC, not NFKC: one letter written two ways matches, but a superscript 6 is never the digit 6.
const normalize = (text) => text.normalize('NFC').replace(/\s+/g, ' ').trim();

function validDate(text) {
  if (typeof text !== 'string') return false;
  const m = DATE.exec(text);
  // The store keeps these as PostgreSQL dates, which have no year zero.
  if (!m || m[1] === '0000') return false;
  const d = new Date(0);
  d.setUTCFullYear(+m[1], +m[2] - 1, +m[3]);
  return d.getUTCFullYear() === +m[1] && d.getUTCMonth() === +m[2] - 1 && d.getUTCDate() === +m[3];
}

// Numbers are exact fractions { num, den } of BigInts, den > 0 and the two reduced, so no digit a source states is
// lost before the comparison. A fraction past MOST_BITS is refused: it can only come from arithmetic no report needs,
// and reducing it would make the check slow.
const MOST_BITS = 4096;
const bits = (n) => (n < 0n ? -n : n).toString(2).length;
const gcd = (a, b) => {
  for (a = a < 0n ? -a : a; b; ) [a, b] = [b, a % b];
  return a;
};
function fraction(num, den) {
  if (den === 0n) throw new Error('divides by zero');
  if (den < 0n) [num, den] = [-num, -den];
  const g = gcd(num, den);
  const out = { num: num / g, den: den / g };
  if (bits(out.num) > MOST_BITS || bits(out.den) > MOST_BITS) throw new Error('grows past what the check computes');
  return out;
}

function parseDecimal(plain) {
  const [whole, part = ''] = plain.replace(/^\+/, '').split('.');
  return fraction(BigInt(whole + part), 10n ** BigInt(part.length));
}

// The nearest float, scaled by powers of two so a large numerator or denominator never turns into Infinity / Infinity.
function toNumber({ num, den }) {
  const shift = bits(den) - bits(num) + 64;
  return shift >= 0 ? Number((num << BigInt(shift)) / den) * 2 ** -shift : Number(num / (den << BigInt(-shift))) * 2 ** -shift;
}

function numberOf(value) {
  const plain = value.replace(/[,\s]/g, '').replace(/\u2212/g, '-').replace(/%$/, '');
  if (!NUMBER.test(plain)) return null;
  try {
    const n = parseDecimal(plain);
    return Number.isFinite(toNumber(n)) ? n : null;
  } catch {
    return null;
  }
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
    const origin = typeof s.origin === 'string' ? normalize(s.origin).toLowerCase() : '';
    if (s.origin !== undefined && !origin) fail(s.id, '"origin" names who first published what the document says');
    if (s.first_hand !== undefined && typeof s.first_hand !== 'boolean') fail(s.id, '"first_hand" is true or false');
    const firstHand = s.first_hand === true;
    sources.set(s.id, { id: s.id, url: url.href, title, published, start, end, readAt: s.read_at, origin, firstHand });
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
      if (computed !== null && !Number.isFinite(toNumber(computed))) fail(where, '"calc.expr" gives a number too large to state');
      calc = { computed, digits, claimed };
    }
    if (c.key !== undefined && typeof c.key !== 'boolean') fail(where, '"key" is true or false');
    const key = c.key === true ? parseKey(c, items, sources, (what) => fail(where, what)) : null;
    claims.push({ id: c.id, evidence: items, calc, key });
  });
  return problems.length ? { problems } : { input: { sources: [...sources.values()], claims } };
}

// What a key claim, one the answer turns on, carries besides its evidence: who first published each source it rests on,
// and the search for the opposite with the sources read in it.
function parseKey(claim, evidence, sources, fail) {
  const rests = new Set(evidence.map((e) => e.source).filter((id) => sources.has(id)));
  for (const id of rests) if (!sources.get(id).origin) fail(`rests on "${id}", which needs an "origin"`);
  const { search, read, holds } = claim.counter ?? {};
  if (typeof search !== 'string' || !search.trim() || !Array.isArray(read) || typeof holds !== 'boolean') {
    fail('a key claim needs a "counter" with "search", "read" and "holds"');
    return null;
  }
  for (const id of read) if (!sources.has(id)) fail(`"counter.read" names ${JSON.stringify(id)}, which is not in "sources"`);
  if (read.every((id) => rests.has(id))) fail('"counter.read" needs a source the claim does not rest on');
  return {
    origins: new Set([...rests].map((id) => sources.get(id).origin)).size,
    firstHand: [...rests].some((id) => sources.get(id).firstHand),
    read,
    holds,
  };
}

// Why a key claim does not stand although its quotes may be found.
function keyReasons({ origins, firstHand, read, holds }, opened) {
  const reasons = [];
  if (origins === 1 && !firstHand) reasons.push('its sources share one origin, and none is first-hand');
  for (const id of read) if (!opened.get(id).opens) reasons.push(`the counter-search source ${id} did not open`);
  if (!holds) reasons.push('its counter-search refuted it');
  return reasons;
}

// The report's table has one row per source: its title, the day it was published, the period it covers and the day it
// was read, with "unknown" for a time the document does not state. Gives each source whose row is missing.
function unlisted(sources, report) {
  const rows = report.split('\n').map((line) => normalize(line).split(/ ?(?<!\\)\| ?/).join(' | ').trim());
  return sources.flatMap(({ id, title, published, start, end, readAt }) => {
    const period = start === null ? 'unknown' : `${start} to ${end}`;
    const name = normalize(title).replaceAll('|', '\\|');
    const needed = `| ${name} | ${published ?? 'unknown'} | ${period} | ${readAt.slice(0, 10)} |`;
    const at = rows.indexOf(needed);
    if (at < 0) return [`${id}: report.md needs this row in its table of sources: ${needed}`];
    rows.splice(at, 1);
    return [];
  });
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
    if (NUMBER.test(t)) return { value: parseDecimal(t) };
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
  if ('value' in node) return node.value;
  if ('name' in node) return vars.get(node.name);
  const a = evaluate(node.a, vars);
  if (node.op === 'neg') return fraction(-a.num, a.den);
  const b = evaluate(node.b, vars);
  if (node.op === '+') return fraction(a.num * b.den + b.num * a.den, a.den * b.den);
  if (node.op === '-') return fraction(a.num * b.den - b.num * a.den, a.den * b.den);
  if (node.op === '*') return fraction(a.num * b.num, a.den * b.den);
  return fraction(a.num * b.den, a.den * b.num);
}

// The page text, read left to right once, as a browser shows it. A comment is dropped and a CDATA section becomes a
// space, each to its end; a tag runs to its closing > outside quotes, and the inside of a script or style to its end
// tag. Each runs to the end of the page when its end is missing. A < that starts no tag is text. Entities are decoded
// last, so they never form a tag.
const RAW = new Map([['script', /<\/script\s*>/gi], ['style', /<\/style\s*>/gi]]);
// Formatting that stays inside a line of text: dropping these tags leaves their neighbors touching, as on the page.
// Every other tag, sub and sup included, becomes a space, which can only keep text apart, never join it wrongly.
const INLINE = new Set(['a', 'abbr', 'b', 'bdi', 'bdo', 'cite', 'code', 'data', 'del', 'dfn', 'em', 'i', 'ins', 'kbd',
  'mark', 'q', 's', 'samp', 'small', 'span', 'strong', 'time', 'u', 'var']);
function decode(html) {
  // Positions are taken on `html` itself: lowercasing can change a string's length (U+0130 becomes two characters).
  const past = (end, from) => {
    const i = html.indexOf(end, from);
    return i < 0 ? html.length : i + end.length;
  };
  let text = '';
  let at = 0;
  while (at < html.length) {
    const lt = html.indexOf('<', at);
    if (lt < 0) {
      text += html.slice(at);
      break;
    }
    text += html.slice(at, lt);
    if (html.startsWith('<!--', lt)) {
      at = past('-->', lt + 4);
      continue;
    }
    if (html.slice(lt, lt + 9).toUpperCase() === '<![CDATA[') {
      text += ' ';
      at = past(']]>', lt + 9);
      continue;
    }
    if (!/[A-Za-z/?!]/.test(html[lt + 1] ?? '')) {
      text += '<';
      at = lt + 1;
      continue;
    }
    let end = lt + 1;
    for (let quote = null; end < html.length; end++) {
      const ch = html[end];
      if (quote) {
        if (ch === quote) quote = null;
      } else if (ch === '"' || ch === "'") quote = ch;
      else if (ch === '>') break;
    }
    const closing = html[lt + 1] === '/';
    const name = /^\/?([^\s/>]*)/.exec(html.slice(lt + 1, end))[1].toLowerCase();
    text += INLINE.has(name) ? '' : ' ';
    at = end + 1;
    const raw = closing ? undefined : RAW.get(name);
    if (raw && end < html.length) {
      raw.lastIndex = at;
      const close = raw.exec(html);
      at = close ? close.index + close[0].length : html.length;
    }
  }
  return text.replace(/&(#x[0-9a-f]+|#\d+|[A-Za-z][A-Za-z0-9]*);/gi, (whole, ref) => {
    if (ref[0] !== '#') return ENTITIES.get(ref) ?? whole;
    const code = ref[1] === 'x' || ref[1] === 'X' ? parseInt(ref.slice(2), 16) : parseInt(ref.slice(1), 10);
    return code <= 0x10ffff ? String.fromCodePoint(code) : whole;
  });
}

// The permission side judges the first address and each redirect on its own and returns the final
// outcome; this script hands it the address and opens nothing itself.
async function open(url, read) {
  let got;
  try { got = await read(url); } catch (err) { got = { outcome: 'failed', reason: err?.message }; }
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
      // Stated to `digits` places, the value stands for half a unit of the last place either way:
      // |computed - claimed| <= 1 / (2 * 10^digits), compared exactly.
      const diff = computed.num * claimed.den - claimed.num * computed.den;
      const matches = 2n * (diff < 0n ? -diff : diff) * 10n ** BigInt(digits) <= computed.den * claimed.den;
      out.calc = { claimed: toNumber(claimed), computed: toNumber(computed), matches };
    }
    if (c.key) out.reasons = keyReasons(c.key, opened);
    if (!evidence.length) out.verdict = 'unverified';
    else if (evidence.some((e) => !e.found) || out.calc?.matches === false || out.reasons?.length) out.verdict = 'failed';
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
  let report;
  try {
    report = readFileSync(join(cwd, 'report.md'), 'utf8');
  } catch (err) {
    return invalid([`cannot read report.md: ${err.message}`]);
  }
  const missing = unlisted(parsed.input.sources, report);
  if (missing.length) return invalid(missing);
  const out = await check(parsed.input, read);
  return { code: out.result === 'passed' ? 0 : 1, out };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === realpathSync(process.argv[1])) {
  const { code, out } = await main(process.argv.slice(2), { cwd: process.cwd(), read: NO_APPROVED_READ });
  process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
  process.exitCode = code;
}
