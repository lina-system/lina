#!/usr/bin/env node
// Join hard-wrapped markdown paragraphs and list items onto one source line, preserving blocks and hard breaks.
// Usage: node unwrap.mjs <paths...> [--json] [--write]
// Exit codes: 0 clean or rewritten; 3 wrapped text found; 1 proof failure; 2 usage or unreadable input.
import { existsSync, readFileSync, readdirSync, realpathSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { resolve, relative, isAbsolute, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node unwrap.mjs <paths...> [--json] [--write]';
export class InputError extends Error {}
const SKIP_DIRS = new Set(['.git', 'node_modules']), MARKDOWN = /\.(?:md|markdown)$/i, HARD_BREAK = /(?: {2,}|\\)$/;
const FENCE_OPEN = /^\s*(\x60{3,}|~{3,})(.*)$/, FENCE_CLOSE = /^\s*(\x60{3,}|~{3,})\s*$/, THEMATIC = /^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/;
const SETEXT = /^\s{0,3}(?:=+|-+)\s*$/, ATX = /^\s{0,3}#{1,6}(?:\s|$)/, QUOTE = /^\s*>/, TABLE_ROW = /^\s*\|/;
const TABLE_DELIM = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/, LIST = /^(\s*)([-*+]|\d{1,9}[.)])(?:(\s+)|$)/, REF_DEF = /^\s{0,3}\[[^\]]+\]:/, MATH = /^\s*\$\$\s*$/;
const HTML_OPEN = /^\s{0,3}<(!--|\?|!\[CDATA\[|!|\/?([A-Za-z][A-Za-z0-9-]*))/, HTML_LONE_TAG = /^\s{0,3}<\/?[A-Za-z][A-Za-z0-9-]*(?:\s[^<>]*)?\/?>\s*$/, RAW_TEXT_TAGS = new Set(['pre', 'script', 'style', 'textarea']);
const BLOCK_TAGS = new Set('address article aside base basefont blockquote body caption center col colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav noframes ol optgroup option p param search section summary table tbody td tfoot th thead title tr track ul'.split(' '));
const isBlank = (raw) => raw.trim() === '';
const indentOf = (raw) => { let w = 0; for (const c of raw) { if (c === ' ') w++; else if (c === '\t') w += 4 - (w % 4); else break; } return w; };
const fenceOpen = (raw) => { const m = FENCE_OPEN.exec(raw); return !m || (m[1][0] === '\x60' && m[2].includes('\x60')) ? null : { char: m[1][0], length: m[1].length }; };
const fenceCloses = (raw, fence) => { const m = FENCE_CLOSE.exec(raw); return Boolean(m) && m[1][0] === fence.char && m[1].length >= fence.length; };

export function fencedBlocks(lines) {
  const blocks = []; let open = null;
  lines.forEach((raw, index) => {
    if (open) { if (fenceCloses(raw, open)) { blocks.push(lines.slice(open.start, index + 1).join('\n')); open = null; } }
    else { const f = fenceOpen(raw); if (f) open = { ...f, start: index }; }
  });
  if (open) blocks.push(lines.slice(open.start).join('\n'));
  return blocks;
}

function frontmatterEnd(lines) {
  if (!lines.length || lines[0].trimEnd() !== '---') return 0;
  for (let i = 1; i < lines.length; i++) if (lines[i].trimEnd() === '---' || lines[i].trimEnd() === '...') return i + 1;
  return 0;
}

function htmlStart(raw) {
  const m = HTML_OPEN.exec(raw); if (!m) return null;
  if (m[1] === '!--') return { end: /--!?>/ }; if (m[1] === '?') return { end: /\?>/ };
  if (m[1].startsWith('![CDATA[')) return { end: /\]\]>/ }; if (m[1] === '!') return { end: />/ };
  const name = m[2].toLowerCase();
  if (!m[1].startsWith('/') && RAW_TEXT_TAGS.has(name)) return { end: new RegExp('</' + name + '>', 'i') };
  return BLOCK_TAGS.has(name) || HTML_LONE_TAG.test(raw) ? { end: null } : null;
}

export function analyze(lines) {
  const groups = []; let cur = null, mode = null, fence = null, list = null, prevBlank = true;
  const flush = () => {
    if (!cur) return; const unit = cur; cur = null;
    if (unit.protect || unit.lines.slice(1).some((k) => lines[k].includes('|') && TABLE_DELIM.test(lines[k]))) return;
    let run = [unit.lines[0]]; const close = () => { if (run.length > 1) groups.push({ start: run[0], end: run[run.length - 1], kind: unit.kind }); };
    for (const k of unit.lines.slice(1)) if (HARD_BREAK.test(lines[run[run.length - 1]])) { close(); run = [k]; } else run.push(k);
    close();
  };
  const step = (raw, i) => {
    const blank = isBlank(raw);
    if (fence) { if (fenceCloses(raw, fence)) fence = null; return; }
    if (mode) {
      if (mode.type === 'math') { if (MATH.test(raw)) mode = null; return; }
      if (mode.type === 'html-end') { if (mode.end.test(raw)) mode = null; return; }
      if (blank) { if (mode.type !== 'code') mode = null; return; }
      if (mode.type === 'code') { if (indentOf(raw) >= mode.indent) return; mode = null; }
      else if (mode.type === 'html-blank' || !(LIST.test(raw) || ATX.test(raw) || fenceOpen(raw) || THEMATIC.test(raw))) return; else mode = null;
    }
    if (blank) { flush(); return; }
    const indent = indentOf(raw), codeBase = list ? list.contentCol : 0;
    if (list && indent === 0 && prevBlank && !LIST.test(raw)) list = null;
    if (cur && SETEXT.test(raw)) { cur.protect = true; flush(); return; }
    if (prevBlank && indent >= codeBase + 4) { flush(); mode = { type: 'code', indent: codeBase + 4 }; return; }
    if (THEMATIC.test(raw) || ATX.test(raw)) { flush(); if (indent === 0) list = null; return; }
    const opened = fenceOpen(raw); if (opened) { flush(); fence = opened; return; }
    if (MATH.test(raw)) { flush(); mode = { type: 'math' }; return; }
    if (QUOTE.test(raw) || TABLE_ROW.test(raw) || REF_DEF.test(raw)) { flush(); mode = { type: 'quote' }; return; }
    const html = htmlStart(raw); if (html) { flush(); mode = !html.end ? { type: 'html-blank' } : !html.end.test(raw) ? { type: 'html-end', end: html.end } : null; return; }
    const item = LIST.exec(raw);
    if (item) {
      flush(); list = { contentCol: item[1].length + item[2].length + (item[3] && item[3].length <= 4 ? item[3].length : 1) };
      const rest = raw.slice(item[0].length), restFence = fenceOpen(rest);
      if (restFence) fence = restFence; else if (ATX.test(rest) || QUOTE.test(rest) || TABLE_ROW.test(rest) || htmlStart(rest)) mode = { type: 'quote' }; else cur = { kind: 'list item', lines: [i] };
      return;
    }
    if (cur) cur.lines.push(i); else cur = { kind: list ? 'list item' : 'paragraph', lines: [i] };
  };
  for (let i = frontmatterEnd(lines); i < lines.length; i++) { step(lines[i], i); prevBlank = isBlank(lines[i]); }
  flush(); return groups;
}

export function unwrapLines(lines, seps, groups) {
  const outLines = [], outSeps = [];
  for (let i = 0, g = 0; i < lines.length; ) {
    const group = groups[g];
    if (group && group.start === i) {
      const parts = lines.slice(group.start, group.end + 1);
      outLines.push([parts[0].replace(/\s+$/, ''), ...parts.slice(1, -1).map((p) => p.trim()), parts[parts.length - 1].replace(/^\s+/, '')].join(' '));
      outSeps.push(seps[group.end]); i = group.end + 1; g++;
    } else { outLines.push(lines[i]); outSeps.push(seps[i]); i++; }
  }
  return { lines: outLines, seps: outSeps };
}

const normalize = (text) => text.replace(/\s+/g, ' ').trim();
export function prove(before, after) {
  if (normalize(before.join('\n')) !== normalize(after.join('\n'))) return 'whitespace-normalized text differs';
  const blocksBefore = fencedBlocks(before), blocksAfter = fencedBlocks(after), end = frontmatterEnd(before);
  if (blocksBefore.length !== blocksAfter.length || blocksBefore.some((b, k) => b !== blocksAfter[k])) return 'a fenced block changed';
  return frontmatterEnd(after) !== end || before.slice(0, end).join('\n') !== after.slice(0, end).join('\n') ? 'frontmatter changed' : null;
}

const split = (text) => { const parts = text.split(/(\r?\n)/), lines = [], seps = []; for (let i = 0; i < parts.length; i += 2) { lines.push(parts[i]); seps.push(parts[i + 1] ?? ''); } return { lines, seps }; };
const display = (file) => { const rel = relative(process.cwd(), file); return (rel && !rel.startsWith('..') && !isAbsolute(rel) ? rel : file).split(sep).join('/'); };
const walk = (dir, files) => { for (const e of readdirSync(dir, { withFileTypes: true })) { const full = resolve(dir, e.name); if (e.isDirectory()) { if (!SKIP_DIRS.has(e.name)) walk(full, files); } else if (e.isFile() && MARKDOWN.test(e.name)) files.push(full); } };

export function unwrap(paths, { write = false } = {}) {
  const wrapped = [], written = [], failed = []; let scanned = 0;
  for (const raw of paths) {
    const arg = resolve(raw); if (!existsSync(arg)) throw new InputError('no such path: ' + raw);
    const files = []; if (statSync(arg).isDirectory()) walk(arg, files); else files.push(arg);
    for (const file of files.sort()) {
      const buffer = readFileSync(file); if (buffer.includes(0)) continue; scanned++;
      let text = buffer.toString('utf8'); const bom = text.startsWith('\uFEFF'); if (bom) text = text.slice(1);
      const { lines, seps } = split(text), groups = analyze(lines), name = display(file);
      for (const group of groups) wrapped.push({ file: name, line: group.start + 1, lines: group.end - group.start + 1, kind: group.kind });
      if (!write || !groups.length) continue;
      const next = unwrapLines(lines, seps, groups), reason = prove(lines, next.lines);
      if (reason) { failed.push({ file: name, reason }); continue; }
      const temp = file + '.unwrap.tmp'; writeFileSync(temp, (bom ? '\uFEFF' : '') + next.lines.map((l, k) => l + next.seps[k]).join('')); renameSync(temp, file); written.push(name);
    }
  }
  return { scanned, wrapped, written, failed };
}

export const format = (result, write) => [
  ...result.wrapped.map((w) => w.file + ':' + w.line + '  ' + w.kind + ', ' + w.lines + ' lines'),
  ...result.failed.map((f) => 'proof failed, left unchanged: ' + f.file + ' (' + f.reason + ')'),
  result.wrapped.length + ' wrapped paragraph(s) or list item(s) in ' + new Set(result.wrapped.map((w) => w.file)).size + ' of ' + result.scanned + ' file(s)' + (write ? ', ' + result.written.length + ' file(s) rewritten' : ''),
].join('\n');

export function main(argv) {
  let values, positionals;
  try { ({ values, positionals } = parseArgs({ args: argv, allowPositionals: true, options: { json: { type: 'boolean' }, write: { type: 'boolean' }, help: { type: 'boolean' } } })); }
  catch (error) { if (typeof error.code === 'string' && error.code.startsWith('ERR_PARSE_ARGS')) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  if (values.help) { console.log(USAGE); return 0; }
  if (!positionals.length) { console.error('name at least one file or directory\n' + USAGE); return 2; }
  try { const result = unwrap(positionals, { write: Boolean(values.write) }); console.log(values.json ? JSON.stringify(result) : format(result, Boolean(values.write))); return result.failed.length ? 1 : values.write ? 0 : result.wrapped.length ? 3 : 0; }
  catch (error) { if (error instanceof InputError) { console.error('unwrap: ' + error.message + '\n' + USAGE); return 2; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
