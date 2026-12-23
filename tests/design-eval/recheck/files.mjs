// Reads the cases, the choices and the recorded results, and refuses records that contradict themselves.
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const digest = (value) => sha256(JSON.stringify(value)).slice(0, 16);
const json = (...path) => JSON.parse(readFileSync(join(...path), 'utf8'));
const need = (ok, why) => { if (!ok) throw new Error(why); };

/** The grader's set, plus what the recheck has to know about each goal (cases.json). */
function readCases(root) {
  const set = json(root, 'set', 'set.json');
  const hash = (folder, names) => names.map((name) => [name, sha256(readFileSync(join(root, 'set', folder, name)))]);
  return Object.fromEntries(json(root, 'set', 'cases.json').map((kase) => {
    const goal = set.goals.find((one) => one.id === kase.goal);
    need(goal, `case ${kase.goal} is not a goal of the set`);
    const input = digest([goal.sentence, hash('materials', kase.materials), kase.kits, kase.needs, kase.representations]);
    const test = digest([set.review, goal.done_when, goal.proof, goal.repository, hash('checks', kase.checks), kase.passes, kase.trial]);
    need(kase.input === input && kase.test === test,
      `case ${kase.goal} changed: raise its version and set input ${input} and test ${test}`);
    return [kase.goal, { ...kase, items: goal.done_when.length }];
  }));
}

export function readData(root) {
  const cases = readCases(root);
  const { inventory, setups, choices } = json(root, 'choices.json');
  for (const choice of choices) {
    const kase = cases[choice.case];
    need(choice.alternatives.length + choice.dismissed.length > 0, `${choice.case} has nothing to compare with`);
    for (const name of [choice.current, ...choice.alternatives, ...choice.dismissed]) {
      const { kit } = setups[name];
      need(kit === null || kase.kits.includes(kit), `${name} uses ${kit}, which ${choice.case} does not allow`);
    }
  }
  return { cases, inventory, setups, choices };
}

/** What a change may set on an item of the inventory. */
const FIELDS = {
  version: (value) => typeof value === 'string',
  available: (value) => typeof value === 'boolean',
  capabilities: (value) => Array.isArray(value) && value.every((one) => typeof one === 'string'),
};

/** The change is written by hand, and a slip in it would read as nothing to recheck. */
export function readChange(root, batch, { inventory }) {
  const change = json(root, 'results', batch, 'change.json');
  const unknown = Object.keys(change).filter((key) => !['says', 'items'].includes(key));
  need(unknown.length === 0, `the change has unknown fields: ${unknown.join(', ')}`);
  need(Object.keys(change.items ?? {}).length > 0, 'the change names no item');
  for (const [name, fields] of Object.entries(change.items)) {
    need(Object.hasOwn(inventory, name),
      `the change names ${name}, which is not in the inventory of choices.json. Add a new model or kit there first, as unavailable`);
    need(Object.keys(fields).length > 0, `the change sets nothing on ${name}`);
    for (const [field, value] of Object.entries(fields)) {
      need(Object.hasOwn(FIELDS, field), `the change sets ${field} on ${name}, and only ${Object.keys(FIELDS).join(', ')} can change`);
      need(FIELDS[field](value), `the change sets ${field} on ${name} to a value of the wrong type`);
    }
    need(Object.entries(fields).some(([field, value]) => !isDeepStrictEqual(value, inventory[name][field])),
      `the change sets ${name} to what it already is`);
  }
  return change;
}

/** Every `<n>.grades.json` of a batch is one blind pass, as `lina-core goals grade` writes it. runs.json says how each run was made. */
export function readResults(root, batch, { cases, inventory, setups, choices }) {
  const folder = join(root, 'results', batch);
  const { label, runs } = json(folder, 'runs.json');
  const names = [...Object.keys(inventory), ...Object.keys(setups)];
  // A small trial is run by the setups of the case it stands before.
  const offered = (id) => choices.filter((choice) => choice.case === id || cases[choice.case].trial === id)
    .flatMap(({ current, alternatives, dismissed }) => [current, ...alternatives, ...dismissed]);
  const seen = new Set();
  const passes = readdirSync(folder).filter((name) => name.endsWith('.grades.json')).sort().map((name) =>
    json(folder, name).goals.flatMap((goal) => goal.runs.map((graded) => {
      const { run, review, verdict, checks } = graded;
      const side = runs[run];
      need(side, `run ${run} is graded and not in runs.json`);
      need(Object.hasOwn(setups, side.setup), `run ${run} names the setup ${side.setup}, which is not in choices.json`);
      need(!seen.has(run), `run ${run} is graded twice`);
      seen.add(run);
      const kase = cases[goal.goal];
      need(kase, `run ${run} is of ${goal.goal}, which is not a case`);
      need(offered(goal.goal).includes(side.setup), `run ${run} names the setup ${side.setup}, which is not a choice for ${goal.goal}`);
      const { version, input, test } = side.case;
      need(version <= kase.version, `run ${run} is of version ${version} of ${goal.goal}, which is at version ${kase.version}`);
      need(version < kase.version || (input === kase.input && test === kase.test),
        `${goal.goal} changed since run ${run} of the same version: raise its version`);
      need(['pass', 'product_failure', 'scenario_fault'].includes(verdict), `run ${run} has the unknown verdict ${verdict}`);
      need(!review || [1, 2, 3, 4].includes(review.grade), `run ${run} has a grade outside 1 to 4`);
      need(verdict === 'scenario_fault' || checks.every((c) => c.outcome !== 'fault'), `run ${run} says ${verdict} with a check that could not run`);
      const met = review && checks.every((c) => c.outcome === 'pass') && review.items.every((i) => i.met);
      need(verdict !== 'pass' || met, `run ${run} says pass with a failed check or an unmet item`);
      need(verdict !== 'product_failure' || !met, `run ${run} says product_failure with every check passed and every item met`);
      need(verdict !== 'pass' || side.artifacts.length > 0, `run ${run} says pass and delivered no file`);
      need(verdict !== 'pass' || (checks.length > 0 && review.items.length === kase.items),
        `run ${run} says pass without a check, or without a mark for each done-when item`);
      const said = JSON.stringify(review ?? '');
      need(!names.some((one) => said.includes(one)), `the review of ${run} names what made it, so it was not blind`);
      for (const { path, sha256: recorded } of side.artifacts) {
        need(sha256(readFileSync(join(root, 'results', 'artifacts', path))) === recorded, `${path} is not the file ${run} delivered`);
      }
      return { graded_case: goal.goal, graded, side };
    })));
  const ungraded = Object.keys(runs).filter((run) => !seen.has(run));
  need(ungraded.length === 0, `not graded: ${ungraded.join(', ')}`);
  return { label, passes };
}
