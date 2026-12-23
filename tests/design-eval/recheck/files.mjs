// Reads the cases, the choices and the recorded results, and refuses records that contradict themselves.
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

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
    return [kase.goal, kase];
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

export const readChange = (root, batch) => json(root, 'results', batch, 'change.json');

/** Every `<n>.grades.json` of a batch is one blind pass, as `lina-core goals grade` writes it. runs.json says how each run was made. */
export function readResults(root, batch, { inventory, setups }) {
  const folder = join(root, 'results', batch);
  const { label, runs } = json(folder, 'runs.json');
  const names = [...Object.keys(inventory), ...Object.keys(setups)];
  const seen = new Set();
  const passes = readdirSync(folder).filter((name) => name.endsWith('.grades.json')).sort().map((name) =>
    json(folder, name).goals.flatMap((goal) => goal.runs.map((graded) => {
      const { run, review, verdict, checks } = graded;
      const side = runs[run];
      need(side, `run ${run} is graded and not in runs.json`);
      need(!seen.has(run), `run ${run} is graded twice`);
      seen.add(run);
      need(verdict !== 'pass' || (review && checks.every((c) => c.outcome === 'pass') && review.items.every((i) => i.met)),
        `run ${run} says pass with a failed check or an unmet item`);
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
