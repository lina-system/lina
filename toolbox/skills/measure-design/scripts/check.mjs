#!/usr/bin/env node
// Check a list of design values against a measurement.
// Usage: node check.mjs <design.json> <measured.json>          every listed value was measured on the source page
//        node check.mjs <design.json> <measured.json> --built  every value the built page draws is in the list
// Prints one JSON result. Exit codes: 0 passed; 1 failed; 2 a file cannot be checked as written.
import { readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

export const KINDS = ['family', 'size', 'weight', 'line', 'tracking', 'color', 'surface', 'border', 'radius', 'shadow', 'space'];
export class InputError extends Error {}

const text = (v) => typeof v === 'string' && v.trim() !== '';
const same = (value) => value.trim().toLowerCase().replaceAll(/\s+/g, ' ');

export function validate(design, measured) {
  const bad = (message) => { throw new InputError(message); };
  if (!Array.isArray(design?.values) || design.values.length === 0) bad('design.json: `values` is a list with at least one value');
  const names = new Set();
  for (const [i, entry] of design.values.entries()) {
    for (const key of ['name', 'kind', 'value', 'use']) if (!text(entry?.[key])) bad(`design.json: values[${i}].${key} is a text`);
    if (!KINDS.includes(entry.kind)) bad(`design.json: values[${i}].kind is one of ${KINDS.join(', ')}`);
    if (names.has(entry.name)) bad(`design.json: the name ${entry.name} is used twice`);
    names.add(entry.name);
  }
  if (measured?.kinds === null || typeof measured?.kinds !== 'object') bad('measured.json: not a measurement of measure.mjs');
}

/** Listed values the measurement does not hold. */
export function unmeasured(design, measured) {
  return design.values
    .filter(({ kind, value }) => !(measured.kinds[kind] ?? []).some((row) => same(row.value) === same(value)))
    .map(({ name, kind, value }) => `${name}: no ${kind} ${value} was measured`);
}

/** Values the built page draws outside the list, for each kind the list covers, and text that is hard to read. */
export function unlisted(design, measured) {
  const problems = [];
  for (const kind of KINDS) {
    const listed = new Set(design.values.filter((v) => v.kind === kind).map((v) => same(v.value)));
    if (listed.size === 0) continue;
    for (const row of measured.kinds[kind] ?? [])
      if (!listed.has(same(row.value))) problems.push(`${kind} ${row.value} is not in the list (${row.example}, ${row.views.join(' ')})`);
  }
  for (const pair of measured.kinds.pair ?? []) {
    const least = pair.large ? 3 : 4.5;
    if (pair.contrast !== null && pair.contrast < least)
      problems.push(`text ${pair.value} on ${pair.on} has contrast ${pair.contrast}, below ${least} (${pair.example}, ${pair.views.join(' ')})`);
  }
  return problems;
}

function main() {
  const { values, positionals } = parseArgs({ allowPositionals: true, options: { built: { type: 'boolean', default: false } } });
  try {
    if (positionals.length !== 2) throw new InputError('usage: node check.mjs <design.json> <measured.json> [--built]');
    const [design, measured] = positionals.map((file) => {
      try {
        return JSON.parse(readFileSync(file, 'utf8'));
      } catch (error) {
        throw new InputError(`${file}: ${error.message}`);
      }
    });
    validate(design, measured);
    const problems = values.built ? unlisted(design, measured) : unmeasured(design, measured);
    const listed = new Set(design.values.map((v) => v.kind));
    const unchecked = values.built ? KINDS.filter((kind) => !listed.has(kind) && measured.kinds[kind]?.length) : [];
    console.log(JSON.stringify({ result: problems.length ? 'failed' : 'passed', problems, unchecked }, null, 1));
    process.exitCode = problems.length ? 1 : 0;
  } catch (error) {
    if (!(error instanceof InputError)) throw error;
    console.log(JSON.stringify({ result: 'invalid', problems: [error.message] }));
    process.exitCode = 2;
  }
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) main();
