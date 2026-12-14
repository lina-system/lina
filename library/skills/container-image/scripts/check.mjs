#!/usr/bin/env node
// Checks a Dockerfile against the container image contract of docs/core/nodes.md#container-images-for-runs.
//
//   node check.mjs <Dockerfile> --tag <goal>-<issue>:<short-tag> [--label key=value]... [--build-arg key=value]...
//   node check.mjs <Dockerfile> --base [--label key=value]... [--build-arg key=value]...
//
// Prints one line per broken rule and exits 1, or prints `ok` and exits 0.
import { readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const RUN_LABELS = ['lina.run', 'lina.goal', 'lina.expires', 'lina.node'];
const DIGEST = /^sha256:[0-9a-f]{64}$/;
const SECRET_NAME = /(TOKEN|SECRET|PASSWORD|PASSWD|PRIVATE_KEY|API_?KEY|ACCESS_KEY|CREDENTIAL)/i;
const SECRET_FILE = /(^|\/)(\.env(\.[^/]*)?|\.netrc|\.npmrc|\.pypirc|\.ssh|id_(rsa|ed25519|ecdsa|dsa)[^/]*|[^/]*\.(pem|key|p12|pfx))$/;

function parseArgs(argv) {
  const opts = { file: null, base: false, tag: null, labels: {}, buildArgs: {}, now: Math.floor(Date.now() / 1000) };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const pair = () => {
      const v = argv[++i] ?? '';
      const at = v.indexOf('=');
      if (at < 1) throw new Error(`${a} takes key=value, got ${JSON.stringify(v)}`);
      return [v.slice(0, at), v.slice(at + 1)];
    };
    if (a === '--base') opts.base = true;
    else if (a === '--tag') opts.tag = argv[++i] ?? '';
    else if (a === '--label') { const [k, v] = pair(); opts.labels[k] = v; }
    else if (a === '--build-arg') { const [k, v] = pair(); opts.buildArgs[k] = v; }
    else if (a === '--now') opts.now = Number(argv[++i]);
    else if (!opts.file && !a.startsWith('--')) opts.file = a;
    else throw new Error(`unknown argument ${JSON.stringify(a)}`);
  }
  if (!opts.file) throw new Error('name the Dockerfile to check');
  return opts;
}

// Splits shell-like words, keeping quoted text together and dropping the quotes.
function words(text) {
  const out = [];
  let cur = '', quote = null, any = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quote) {
      if (c === quote) quote = null;
      else if (c === '\\' && quote === '"' && i + 1 < text.length) cur += text[++i];
      else cur += c;
    } else if (c === '"' || c === "'") { quote = c; any = true; }
    else if (/\s/.test(c)) { if (cur || any) out.push(cur); cur = ''; any = false; }
    else cur += c;
  }
  if (cur || any) out.push(cur);
  return out;
}

function instructions(text) {
  const out = [];
  let buf = '', start = 0;
  text.split(/\r?\n/).forEach((line, i) => {
    if (!buf && /^\s*(#|$)/.test(line)) return;
    if (!buf) start = i + 1;
    if (/\\\s*$/.test(line)) { buf += line.replace(/\\\s*$/, ' '); return; }
    buf += line;
    const m = buf.trim().match(/^(\S+)\s*([\s\S]*)$/);
    out.push({ line: start, op: m[1].toUpperCase(), rest: m[2] });
    buf = '';
  });
  return out;
}

function expiresAt(value) {
  if (/^\d+$/.test(value)) return Number(value);
  if (/^\d{4}-\d{2}-\d{2}$/.test(value)) return Date.parse(`${value}T00:00:00Z`) / 1000;
  if (/^\d{4}-\d{2}-\d{2}T[\d:.]+(Z|[+-]00:?00)$/.test(value)) return Date.parse(value) / 1000;
  return NaN;
}

function check(text, opts) {
  const problems = [];
  const at = (line, msg) => problems.push({ line, msg });
  // docker build's ARG scopes: an ARG before the first FROM is global and serves FROM lines; a stage sees only the
  // ARGs it declares, and a declaration without a default takes the global value.
  const given = opts.buildArgs;
  const global = {};
  let scope = global;
  const sub = (s, vars = scope) => s.replace(/\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?/g, (m, k) => (k in vars ? vars[k] : m));
  const stages = new Map();
  let from = null;
  let labels = {};

  for (const ins of instructions(text)) {
    const w = words(ins.rest);
    switch (ins.op) {
      case 'ARG':
      case 'ENV': {
        const pairs = ins.op === 'ENV' && w.length === 2 && !w[0].includes('=') ? [[w[0], w[1]]]
          : w.map(x => (x.includes('=') ? [x.slice(0, x.indexOf('=')), x.slice(x.indexOf('=') + 1)] : [x, undefined]));
        for (const [k, v] of pairs) {
          if (SECRET_NAME.test(k)) at(ins.line, `${ins.op} ${k} puts a secret into the image; pass it to the container at start with -e ${k}`);
          if (ins.op !== 'ARG') continue;
          const value = k in given ? given[k] : v !== undefined ? sub(v) : scope === global ? undefined : global[k];
          if (value !== undefined) scope[k] = value;
        }
        break;
      }
      case 'FROM': {
        const ref = sub(w.filter(x => !x.startsWith('--'))[0] ?? '', global);
        scope = {};
        const as = w.findIndex(x => x.toUpperCase() === 'AS');
        const pinned = ref.match(/@(sha256:[0-9a-f]{64})$/);
        const parent = stages.get(ref);
        from = { line: ins.line, ref, stage: Boolean(parent), digest: parent ? parent.digest : pinned?.[1] ?? null };
        // A stage built FROM an earlier stage keeps that stage's labels, as docker build does.
        labels = parent ? { ...parent.labels } : {};
        if (as > 0) stages.set(w[as + 1], { digest: from.digest, labels });
        if (/:latest(@|$)/.test(ref)) at(ins.line, `FROM ${ref} uses :latest; pin the base by digest`);
        if (!opts.base && !from.stage && !pinned) at(ins.line, `FROM ${ref} is not pinned; write FROM <base>@sha256:<digest>, the base image the run's node holds (docker images --digests --filter label=lina.image.role=base)`);
        if (opts.base && !from.stage && !pinned && !/:[^/]+$/.test(ref)) at(ins.line, `FROM ${ref} names no version; give a tag or a digest`);
        break;
      }
      case 'LABEL': {
        for (let i = 0; i < w.length; i++) {
          const x = w[i];
          if (x.includes('=')) labels[x.slice(0, x.indexOf('='))] = sub(x.slice(x.indexOf('=') + 1));
          else { labels[x] = sub(w.slice(i + 1).join(' ')); break; }
        }
        break;
      }
      case 'VOLUME':
        at(ins.line, `VOLUME ${ins.rest.trim()} declares a volume; remove it (a run mounts only its own folders, and a node refuses an image with a volume its mounts do not cover)`);
        break;
      case 'COPY':
      case 'ADD':
        for (const src of w.filter(x => !x.startsWith('--')).slice(0, -1)) {
          if (SECRET_FILE.test(src.replace(/\/+$/, ''))) at(ins.line, `${ins.op} ${src} puts a secret file into the image; give the run the value as an environment variable instead`);
        }
        break;
      default:
    }
  }

  if (!from) {
    at(0, 'no FROM line');
    return problems;
  }
  const all = { ...labels, ...opts.labels };
  const line = from.line;
  for (const k of RUN_LABELS) {
    if (k in all) at(line, `label ${k} is set by the node for images a run builds; remove it`);
  }
  const want = opts.base ? 'base' : 'task';
  if (all['lina.image.role'] !== want) at(line, `label lina.image.role must be ${want}`);
  for (const k of ['lina.owner', 'lina.source']) {
    if (!all[k] || /\$/.test(all[k])) at(line, `label ${k} is missing`);
  }
  if (opts.base) {
    for (const k of ['lina.image.expires', 'lina.base.digest']) {
      if (k in all) at(line, `label ${k} belongs on task images only; a base image is kept until it is replaced`);
    }
  } else {
    const exp = all['lina.image.expires'];
    const when = exp === undefined ? NaN : expiresAt(exp);
    if (exp === undefined) at(line, 'label lina.image.expires is missing; give the UTC date the image may be removed, 7 days ahead by default');
    else if (Number.isNaN(when)) at(line, `label lina.image.expires=${exp} is neither Unix seconds nor a UTC date (YYYY-MM-DD or ISO-8601 ending in Z)`);
    else if (when <= opts.now) at(line, `label lina.image.expires=${exp} has already passed`);
    const base = all['lina.base.digest'];
    if (!base || !DIGEST.test(base)) at(line, 'label lina.base.digest must be the sha256:<digest> of the base in FROM');
    else if (from.digest && base !== from.digest) at(line, `label lina.base.digest=${base} differs from the digest in FROM (${from.digest})`);
    if (!opts.tag) at(0, 'name the image with --tag <goal>-<issue>:<short-tag>');
    else {
      const m = opts.tag.match(/^(?:.*\/)?([a-z0-9]+(?:[._-][a-z0-9]+)*-[0-9]+):([A-Za-z0-9_][A-Za-z0-9_.-]{0,127})$/);
      if (!m) at(0, `tag ${opts.tag} is not <goal>-<issue>:<short-tag>, for example thumbs-42:vips`);
      else if (m[2] === 'latest') at(0, `tag ${opts.tag} uses latest; give a short tag that names the change`);
    }
  }
  return problems;
}

function main(argv) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (e) {
    console.error(e.message);
    return 2;
  }
  const problems = check(readFileSync(opts.file, 'utf8'), opts);
  for (const p of problems) console.log(`${opts.file}:${p.line}: ${p.msg}`);
  if (problems.length) return 1;
  console.log(`ok: the ${opts.base ? 'base' : 'task'} image contract holds`);
  return 0;
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
