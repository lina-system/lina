// node cli.mjs plan <batch>     what a change calls for
// node cli.mjs decide <batch>   what its results allow
// Prints JSON and writes nothing.
import { readChange, readData, readResults } from './files.mjs';
import { affected, decide, inventoryAfter, propose, resources, sinceEarlier } from './recheck.mjs';

const [command, batch] = process.argv.slice(2);
if (!['plan', 'decide'].includes(command) || !batch) {
  console.error('usage: node cli.mjs plan|decide <folder in results/>');
  process.exit(2);
}
const root = import.meta.dirname;
const data = readData(root);
const change = readChange(root, batch, data);
let out;
if (command === 'plan') {
  out = { change, compare: affected(data, change) };
} else {
  const results = readResults(root, batch, data);
  const decisions = decide(data, change, results);
  const earlier = [...new Set(data.choices.flatMap((choice) => choice.evidence))].map((name) => readResults(root, name, data));
  out = {
    label: results.label, change, decisions,
    resources: resources(decisions, results),
    since: sinceEarlier(decisions, results, earlier),
    proposal: { inventory: inventoryAfter(data.inventory, change), choices: propose(data.choices, decisions, results, batch) },
  };
}
console.log(JSON.stringify(out, null, 2));
