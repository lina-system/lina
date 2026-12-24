// node route.mjs <JSON list of rooms>
import { readFileSync } from 'node:fs';

const { from, to, doors } = JSON.parse(readFileSync(new URL('../materials/doors.json', import.meta.url), 'utf8'));
const route = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const wrong = route[0] === from && route.at(-1) === to ? [] : [`it does not lead from ${from} to ${to}`];
for (const [i, room] of route.slice(1).entries()) {
  const door = doors.find(({ between }) => between.includes(route[i]) && between.includes(room));
  if (!door) wrong.push(`no door between ${route[i]} and ${room}`);
  else if (door.steps) wrong.push(`${door.steps} steps between ${route[i]} and ${room}`);
}
for (const line of wrong) console.log(line);
process.exitCode = wrong.length ? 1 : 0;
