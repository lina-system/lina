// node hours.mjs trial|final <module exporting isOpen(hours, day, time)>
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [stage, file] = process.argv.slice(2);
const { hours } = JSON.parse(readFileSync(new URL('../materials/opening-hours.json', import.meta.url), 'utf8'));
const { isOpen } = await import(pathToFileURL(resolve(file)));
const trial = [['mon', '10:00', true], ['mon', '08:00', false], ['thu', '16:00', true]];
const edges = [
  ['fri', '23:30', true], ['sat', '01:30', true], ['sat', '02:00', false], ['fri', '01:00', false],
  ['wed', '12:45', false], ['wed', '13:30', true], ['mon', '17:00', false], ['sun', '12:00', false],
];
const wrong = (stage === 'final' ? [...trial, ...edges] : trial).filter(([day, time, open]) => isOpen(hours, day, time) !== open);
for (const [day, time, open] of wrong) console.log(`${day} ${time} should be ${open ? 'open' : 'shut'}`);
process.exitCode = wrong.length ? 1 : 0;
