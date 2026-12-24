import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { readChange, readData, readResults } from './files.mjs';
import { affected, decide, propose, sinceEarlier } from './recheck.mjs';

const root = import.meta.dirname;
const BATCHES = ['birch-2', 'birch-fast', 'new-inputs', 'alder-gone'];

/** Fresh copies each time, so a test can spoil them. */
function load(batch) {
  const data = readData(root);
  return { data, change: readChange(root, batch, data), results: readResults(root, batch, data) };
}
const printed = (batch) => JSON.parse(spawnSync(process.execPath, [join(root, 'cli.mjs'), 'decide', batch], { encoding: 'utf8' }).stdout);

/** A copy of this folder with one file edited. */
function spoiled(t, file, edit) {
  const copy = mkdtempSync(join(tmpdir(), 'recheck-'));
  t.after(() => rmSync(copy, { recursive: true, force: true }));
  cpSync(root, copy, { recursive: true });
  const text = readFileSync(join(copy, file), 'utf8');
  const after = edit(text);
  assert.notEqual(after, text, `nothing edited in ${file}`);
  writeFileSync(join(copy, file), after);
  return copy;
}
const edited = (change) => (text) => {
  const value = JSON.parse(text);
  change(value);
  return JSON.stringify(value);
};
const run = ({ results }, pass, kase, setup) => results.passes[pass - 1].find((one) => one.graded_case === kase && one.side.setup === setup);
const decided = ({ data, change, results }, kase) => decide(data, change, results).find((one) => one.case === kase);
const fail = ({ graded }) => { graded.verdict = 'product_failure'; };
const BESIDE = 'the run beside it does not count';

test('the recorded result of each case check is what the delivered file gives when the check runs again', () => {
  const data = readData(root);
  const checks = { 'hours-trial': ['hours.mjs', 'trial'], 'hours-final': ['hours.mjs', 'final'], 'step-free-route': ['route.mjs'] };
  const outcomes = new Set();
  for (const batch of ['base', ...BATCHES]) {
    for (const { graded_case: kase, graded, side } of readResults(root, batch, data).passes.flat()) {
      if (!checks[kase]) continue;
      const [script, ...args] = checks[kase];
      const { status } = spawnSync(process.execPath, [join(root, 'set/checks', script), ...args, join(root, 'results/artifacts', side.artifacts[0].path)]);
      const { outcome } = graded.checks.find(({ check }) => check === "the repository's own checks pass");
      assert.equal(status === 0 ? 'pass' : 'fail', outcome, graded.run);
      outcomes.add(`${kase} ${outcome}`);
    }
  }
  assert.ok(outcomes.has('hours-final fail') && outcomes.has('step-free-route fail'), 'a check that never fails shows nothing');
});

test('a change names the cases it reaches and no others', () => {
  const plan = (batch) => {
    const { data, change } = load(batch);
    return affected(data, change).map((one) => [one.case, one.setup, one.against, one.missing.length === 0]);
  };
  assert.deepEqual(plan('birch-2'), [
    ['sign-up-note', 'birch-note', 'alder-note', true],
    ['hours-trial', 'alder-script', 'birch-script', true],
    ['hours-final', 'birch-script', 'alder-script', true],
    ['step-free-route', 'birch-picture', 'alder-picture', false],
  ]);
  assert.deepEqual(plan('new-inputs'), [
    ['step-free-route', 'birch-picture', 'alder-picture', true],
    ['step-free-route', 'alder-table', 'alder-picture', true],
  ]);

  const { data } = load('birch-2');
  const cases = (items) => [...new Set(affected(data, { items }).map((one) => one.case))];
  assert.deepEqual(cases({ 'script-kit': { version: '2' } }), ['hours-trial', 'hours-final', 'step-free-route']);
  assert.deepEqual(cases({ 'synthetic/birch': { capabilities: ['text', 'speech'] } }), []);
});

test('a change that names something unknown is refused, not read as nothing to recheck', (t) => {
  const refused = (change, why) => {
    const copy = spoiled(t, 'results/birch-2/change.json', () => JSON.stringify(change));
    assert.throws(() => readChange(copy, 'birch-2', readData(copy)), why);
  };
  refused({ items: { 'synthetic/brich': { version: '2' } } }, /synthetic\/brich, which is not in the inventory/);
  refused({ items: { birch: { version: '2' } } }, /names birch, which is not in the inventory/);
  refused({ items: { 'synthetic/birch': { verison: '2' } } }, /sets verison on synthetic\/birch, and only version, available, capabilities/);
  refused({ items: { 'synthetic/birch': { available: 'false' } } }, /available on synthetic\/birch to a value of the wrong type/);
  refused({ items: { 'synthetic/birch': { version: 2 } } }, /version on synthetic\/birch to a value of the wrong type/);
  refused({ items: { 'synthetic/birch': { capabilities: 'text' } } }, /capabilities on synthetic\/birch to a value of the wrong type/);
  refused({ items: { 'synthetic/birch': { capabilities: [1] } } }, /capabilities on synthetic\/birch to a value of the wrong type/);
  refused({ items: { 'synthetic/birch': {} } }, /sets nothing on synthetic\/birch/);
  refused({ items: { 'synthetic/birch': { version: '1', capabilities: ['text'] } } }, /sets synthetic\/birch to what it already is/);
  refused({ itmes: { 'synthetic/birch': { version: '2' } } }, /unknown fields: itmes/);
  refused({ says: 'something changed' }, /names no item/);
});

test('a new model joins as unavailable, and the change that makes it available calls for its cases', () => {
  const data = readData(root);
  data.inventory['synthetic/dune'] = { version: '1', available: false, capabilities: ['text'] };
  data.setups['dune-note'] = { model: 'synthetic/dune', kit: null, representation: null };
  data.choices.find((one) => one.case === 'sign-up-note').alternatives.push('dune-note');
  const plan = affected(data, { items: { 'synthetic/dune': { available: true } } });
  assert.deepEqual(plan.map((one) => [one.case, one.setup, one.why, one.missing]), [
    ['sign-up-note', 'dune-note', ['synthetic/dune became available'], []],
  ]);
});

test('an improvement switches, and says that only the model differs', () => {
  const recheck = load('birch-2');
  const { outcome, choice, evidence, candidates } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, choice, candidates[0].changed], ['switch', 'birch-script', ['model']]);
  assert.ok(evidence.includes(run(recheck, 2, 'hours-final', 'birch-script').graded.run));
});

test('a run on other tools is not presented as a difference between models', () => {
  const others = { node: '9.9.9', engine: '9', protocol: 9, checkout: 'other', image: 'other', tool_version: '9' };
  for (const [field, value] of Object.entries(others)) {
    const recheck = load('birch-2');
    // Only the second pass, so a difference in any pass has to show.
    run(recheck, 2, 'hours-final', 'birch-script').side.started_runtime[field] = value;
    const { outcome, choice, because, candidates } = decided(recheck, 'hours-final');
    assert.deepEqual([outcome, choice, candidates[0].changed], ['unverified', 'alder-script', ['model', `started_runtime.${field}`]]);
    assert.match(because, new RegExp(`tools differ too: started_runtime.${field}`));
  }

  // The setup hash covers the branch too: it is shown and does not decide. A field left out equals null.
  const recheck = load('birch-2');
  Object.assign(run(recheck, 1, 'hours-final', 'birch-script').side.started_runtime, { setup: 'other', image: null });
  const { outcome, candidates } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, candidates[0].changed], ['switch', ['model', 'started_runtime.setup']]);
});

test('a quick draft that passes the trial and loses a constraint cannot win the final review', () => {
  const recheck = load('birch-fast');
  assert.equal(run(recheck, 1, 'hours-trial', 'birch-script').graded.verdict, 'pass');
  for (const pass of [1, 2]) {
    const { graded } = run(recheck, pass, 'hours-final', 'birch-script');
    graded.review.grade = 4;
    graded.tokens = 1;
    graded.seconds = 0.1;
  }
  const { outcome, choice, because } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, choice], ['keep', 'alder-script']);
  assert.match(because, /worse in every pass/);
});

test('an inconclusive comparison keeps the current choice', () => {
  const equal = decided(load('birch-2'), 'sign-up-note');
  assert.deepEqual([equal.outcome, equal.choice], ['keep', 'alder-note']);
  assert.match(equal.because, /inconclusive/);

  const mixed = load('birch-2');
  run(mixed, 2, 'hours-final', 'birch-script').graded.review.grade = 3;
  assert.deepEqual([decided(mixed, 'hours-final').outcome, decided(mixed, 'hours-final').choice], ['keep', 'alder-script']);
});

test('one good pass is not enough where the case asks for two', () => {
  const recheck = load('birch-2');
  recheck.results.passes.pop();
  const { outcome, choice, because } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, choice], ['unverified', 'alder-script']);
  assert.match(because, /1 of 2/);
});

test('a pass with two runs of one setup does not count, so no run is picked over the other', () => {
  const recheck = load('birch-2');
  const again = structuredClone(run(recheck, 2, 'hours-final', 'birch-script'));
  again.graded.run = 'again';
  fail(again);
  recheck.results.passes[1].push(again);
  const { outcome, because, candidates } = decided(recheck, 'hours-final');
  assert.equal(outcome, 'unverified');
  assert.match(because, /1 of 2/);
  const twice = 'birch-script ran more than once in this pass';
  assert.deepEqual(candidates[0].ignored, [
    { run: 'birch-2-2-hours-final-birch-script', verdict: 'pass', why: twice },
    { run: 'again', verdict: 'product_failure', why: twice },
    { run: 'birch-2-2-hours-final-alder-script', verdict: 'pass', why: BESIDE },
  ]);
});

test('a failed run of the candidate that does not count is shown with its verdict', () => {
  const extra = (recheck, pass, kase, name) => {
    const one = structuredClone(run(recheck, 1, kase, 'birch-script'));
    one.graded.run = name;
    fail(one);
    (recheck.results.passes[pass - 1] ??= []).push(one);
  };
  const shown = (recheck) => {
    const { outcome, because, candidates } = decided(recheck, 'hours-final');
    assert.deepEqual([outcome, because], ['switch', 'better in every pass that counts']);
    return candidates[0].ignored.map((one) => [one.run, one.verdict, one.why]);
  };

  const alone = load('birch-2');
  extra(alone, 3, 'hours-final', 'third');
  assert.deepEqual(shown(alone), [['third', 'product_failure', 'alder-script has no run in this pass']]);

  const partner = structuredClone(run(alone, 1, 'hours-final', 'alder-script'));
  partner.graded.run = 'fallback';
  partner.graded.routing.at(-1).usage_model = 'synthetic/cedar@1';
  alone.results.passes[2].push(partner);
  assert.deepEqual(shown(alone), [
    ['third', 'product_failure', BESIDE],
    ['fallback', 'pass', 'synthetic/cedar@1 answered, not synthetic/alder@1'],
  ]);

  // A run filed under the current choice by mistake shows which model answered.
  const current = load('birch-2');
  extra(current, 3, 'hours-final', 'misfiled');
  current.results.passes[2][0].side.setup = 'alder-script';
  assert.deepEqual(shown(current), [['misfiled', 'product_failure', 'synthetic/birch@2 answered, not synthetic/alder@1']]);

  const trial = load('birch-2');
  for (const name of ['trial-a', 'trial-b']) extra(trial, 2, 'hours-trial', name);
  const twice = 'birch-script ran more than once in this pass';
  assert.deepEqual(shown(trial), [['trial-a', 'product_failure', twice], ['trial-b', 'product_failure', twice]]);
});

test('a better representation wins where another model does not', () => {
  const { outcome, choice, candidates } = decided(load('new-inputs'), 'step-free-route');
  assert.deepEqual([outcome, choice], ['switch', 'alder-table']);
  assert.deepEqual(candidates.map((one) => [one.setup, one.outcome, one.changed]), [
    ['birch-picture', 'keep', ['model']],
    ['alder-table', 'switch', ['representation']],
  ]);
});

test('two better candidates are compared with each other before either is chosen', () => {
  const recheck = load('new-inputs');
  const { graded } = run(recheck, 1, 'step-free-route', 'birch-picture');
  Object.assign(graded, { verdict: 'pass' });
  const { outcome, choice, because } = decided(recheck, 'step-free-route');
  assert.deepEqual([outcome, choice], ['unverified', 'alder-picture']);
  assert.match(because, /birch-picture and alder-table/);
});

test('a missing capability leaves its case unverified, whatever results are there', () => {
  const recheck = load('new-inputs');
  recheck.change.items['synthetic/birch'] = { version: '2' };
  recheck.change.items['script-kit'] = {};
  Object.assign(run(recheck, 1, 'step-free-route', 'birch-picture').graded, { verdict: 'pass' });
  const { outcome, choice, because } = decided(recheck, 'step-free-route');
  assert.deepEqual([outcome, choice, because], ['unverified', 'alder-picture', 'birch-picture: no image-input']);
});

test('when the current choice is gone, only a candidate that passes itself replaces it', () => {
  const recheck = load('alder-gone');
  assert.deepEqual([decided(recheck, 'sign-up-note').outcome, decided(recheck, 'sign-up-note').choice], ['switch', 'birch-note']);
  fail(run(recheck, 1, 'sign-up-note', 'birch-note'));
  assert.equal(decided(recheck, 'sign-up-note').outcome, 'unverified');
});

test('a result from a fallback model is no evidence for the model that was asked', () => {
  const recheck = load('alder-gone');
  recheck.data.cases['hours-final'].passes = 1;
  const { outcome, candidates } = decided(recheck, 'hours-final');
  assert.equal(outcome, 'unverified');
  assert.deepEqual(candidates[0].ignored.map((one) => one.why), ['synthetic/cedar@1 answered, not synthetic/birch@1']);

  run(recheck, 1, 'hours-final', 'birch-script').graded.routing.at(-1).usage_model = 'synthetic/birch@1';
  assert.equal(decided(recheck, 'hours-final').outcome, 'switch');
});

test('a run counts for a model only if that model made the last attempt of every part', () => {
  const recheck = load('birch-2');
  const candidate = (pass) => run(recheck, pass, 'hours-final', 'birch-script').graded;
  const [asked] = candidate(1).routing;
  const fallback = { ...asked, model: 'synthetic/cedar@1', usage_model: 'synthetic/cedar@1', move: 'substitute', reason: 'unavailable' };
  for (const pass of [1, 2]) candidate(pass).routing = [asked, fallback, { ...asked, part: 'p2' }];
  const { outcome, choice, candidates } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, choice], ['unverified', 'alder-script']);
  assert.equal(candidates[0].ignored[0].why, 'synthetic/cedar@1 and synthetic/birch@2 answered, not synthetic/birch@2');

  // A part that the asked model finished itself counts, whoever tried it before.
  for (const pass of [1, 2]) candidate(pass).routing = [
    { ...fallback, assigned: 'synthetic/cedar@1', move: 'none', reason: null },
    { ...asked, assigned: 'synthetic/cedar@1', move: 'lead', reason: 'failed_check' },
    { ...asked, part: 'p2' },
  ];
  assert.equal(decided(recheck, 'hours-final').outcome, 'switch');
});

test('a run without recorded routing is no evidence for any model', () => {
  const recheck = load('birch-2');
  delete run(recheck, 1, 'hours-final', 'alder-script').graded.routing;
  const { outcome, candidates } = decided(recheck, 'hours-final');
  assert.equal(outcome, 'unverified');
  assert.deepEqual(candidates[0].ignored.map((one) => one.why), [BESIDE, 'no recorded model answered, not synthetic/alder@1']);
});

/** What the second pass of an otherwise winning candidate is refused for after `spoil`. */
function refusedFor(spoil) {
  const recheck = load('birch-2');
  spoil(run(recheck, 2, 'hours-final', 'birch-script'));
  const { outcome, choice, candidates } = decided(recheck, 'hours-final');
  assert.deepEqual([outcome, choice], ['unverified', 'alder-script']);
  const [refused, beside] = candidates[0].ignored.map((one) => one.why);
  assert.equal(beside, BESIDE);
  return refused;
}

test('a run on another version of the kit does not count', () => {
  assert.deepEqual(refusedFor(({ side }) => { side.started_runtime.kit = 'script-kit@0'; }), 'it used script-kit@0, not script-kit@1');
});

test('a run from another representation does not count', () => {
  assert.deepEqual(refusedFor(({ side }) => { side.representation = 'picture'; }), 'it worked from picture, not null');
});

test('a run whose check or review could not run does not count as a failure of the model', () => {
  assert.deepEqual(refusedFor(({ graded }) => { graded.verdict = 'scenario_fault'; }), 'the check or the review could not run');
});

test('a dismissed approach gets its small trial again, and the trial decides if the full review counts', () => {
  const { data, change } = load('birch-2');
  assert.equal(affected(data, change).find((one) => one.case === 'hours-final').trial, 'hours-trial');

  const untried = load('birch-2');
  untried.results.passes[0] = untried.results.passes[0].filter((one) => one.graded_case !== 'hours-trial');
  assert.equal(decided(untried, 'hours-final').outcome, 'unverified');
  assert.match(decided(untried, 'hours-final').because, /small trial hours-trial has no result/);

  const failed = load('birch-2');
  fail(run(failed, 1, 'hours-trial', 'birch-script'));
  assert.equal(decided(failed, 'hours-final').outcome, 'keep');
  assert.match(decided(failed, 'hours-final').because, /failed again/);

  // One failed trial is enough, also beside a good one.
  const mixed = load('birch-2');
  const again = structuredClone(run(mixed, 1, 'hours-trial', 'birch-script'));
  again.graded.run = 'again';
  fail(again);
  mixed.results.passes[1].push(again);
  assert.equal(decided(mixed, 'hours-final').outcome, 'keep');
});

test('a dismissed approach whose trial does not count shows why', () => {
  const recheck = load('birch-2');
  run(recheck, 1, 'hours-trial', 'birch-script').side.case.input = 'older';
  assert.deepEqual(decided(recheck, 'hours-final').candidates[0].ignored.map((one) => one.why), ['the input changed']);
});

test('with the current choice gone, a candidate has to pass its trial and every pass, and nothing is kept', () => {
  const gone = () => {
    const recheck = load('birch-2');
    recheck.change.items['synthetic/alder'] = { available: false };
    return recheck;
  };
  assert.equal(decided(gone(), 'hours-final').outcome, 'switch');
  for (const [pass, kase] of [[1, 'hours-trial'], [1, 'hours-final'], [2, 'hours-final']]) {
    const recheck = gone();
    fail(run(recheck, pass, kase, 'birch-script'));
    assert.equal(decided(recheck, 'hours-final').outcome, 'unverified');
  }
});

test('a differing kit is part of the compared choice and does not block', () => {
  const { data, change, results } = load('birch-2');
  data.inventory['other-kit'] = { ...data.inventory['script-kit'] };
  data.setups['birch-script'].kit = 'other-kit';
  for (const one of results.passes.flat()) if (one.side.setup === 'birch-script') one.side.started_runtime.kit = 'other-kit@1';
  const { outcome, candidates } = decided({ data, change, results }, 'hours-final');
  assert.deepEqual([outcome, candidates[0].changed], ['switch', ['model', 'started_runtime.kit']]);
});

test('a changed model, a changed input and a changed test are told apart', () => {
  const recheck = load('birch-2');
  const earlier = [readResults(root, 'base', recheck.data)];
  const since = () => sinceEarlier(decide(recheck.data, recheck.change, recheck.results), recheck.results, earlier)
    .find((one) => one.run === run(recheck, 1, 'sign-up-note', 'birch-note').graded.run).changed;
  assert.deepEqual(since(), ['model']);

  // A new version of the case: both sides ran on it, so the comparison counts, and the earlier runs differ in input.
  recheck.data.cases['sign-up-note'].input = 'v2';
  for (const setup of ['alder-note', 'birch-note']) run(recheck, 1, 'sign-up-note', setup).side.case.input = 'v2';
  assert.deepEqual(since(), ['model', 'input']);

  for (const part of ['input', 'test']) {
    const mixed = load('birch-2');
    run(mixed, 1, 'hours-final', 'birch-script').side.case[part] = 'older';
    const { outcome, candidates } = decided(mixed, 'hours-final');
    assert.equal(outcome, 'unverified');
    assert.deepEqual(candidates[0].ignored.map((one) => one.why), [`the ${part} changed`, BESIDE]);
  }
});

test('a result made with an older version is not evidence for the new one', () => {
  const recheck = load('birch-2');
  recheck.results.passes = readResults(root, 'base', recheck.data).passes;
  assert.ok(decide(recheck.data, recheck.change, recheck.results).every((one) => one.outcome === 'unverified'));
});

test('time and tokens are recorded and change no decision', () => {
  for (const batch of BATCHES) {
    const recheck = load(batch);
    const before = decide(recheck.data, recheck.change, recheck.results);
    for (const { graded } of recheck.results.passes.flat()) Object.assign(graded, { tokens: 1e9 - graded.tokens, seconds: 1e6 - graded.seconds });
    assert.deepEqual(decide(recheck.data, recheck.change, recheck.results), before);
  }
});

test('the command prints the tokens and seconds of each counted run, outside the decisions', () => {
  const { decisions, resources } = printed('alder-gone');
  // The run that a fallback model answered does not count, so it is not listed.
  assert.deepEqual(resources, [
    { run: 'alder-gone-1-sign-up-note-birch-note', setup: 'birch-note', tokens: 2110, seconds: 14.6 },
    { run: 'alder-gone-1-hours-trial-birch-script', setup: 'birch-script', tokens: 2120, seconds: 14.7 },
  ]);
  assert.doesNotMatch(JSON.stringify(decisions), /tokens|seconds/);
});

test('the command says what differs from the earlier run of each counted run', () => {
  const { since } = printed('birch-2');
  assert.deepEqual(since.find((one) => one.run === 'birch-2-1-sign-up-note-birch-note'),
    { run: 'birch-2-1-sign-up-note-birch-note', earlier: 'base-1-sign-up-note-birch-note', verdict: 'pass', changed: ['model'] });
});

test('an earlier failure on the same versions is shown as a failure', () => {
  const recheck = load('birch-2');
  recheck.change.items = { 'synthetic/alder': { version: '2' } };
  for (const { graded, side } of recheck.results.passes.flat()) {
    graded.routing.at(-1).usage_model = side.setup.startsWith('alder') ? 'synthetic/alder@2' : 'synthetic/birch@1';
  }
  const decisions = decide(recheck.data, recheck.change, recheck.results);
  assert.equal(decisions.find((one) => one.case === 'hours-final').outcome, 'switch');
  const candidate = run(recheck, 1, 'hours-final', 'birch-script').graded.run;
  assert.deepEqual(sinceEarlier(decisions, recheck.results, [readResults(root, 'base', recheck.data)]).find((one) => one.run === candidate),
    { run: candidate, earlier: 'base-1-hours-final-birch-script', verdict: 'product_failure', changed: [] });

  // A pass after it does not hide it, also when it ran on another branch. A failure on other versions says nothing about
  // these, and an older pass is not listed.
  const [base, passed, later, other] = [0, 1, 2, 3].map(() => readResults(root, 'base', recheck.data));
  const first = (results) => run({ results }, 1, 'hours-final', 'birch-script').graded;
  run({ results: base }, 1, 'hours-final', 'birch-script').side.started_runtime.setup = 'another-branch';
  Object.assign(first(passed), { run: 'passed', verdict: 'pass' });
  Object.assign(first(later), { run: 'later', verdict: 'pass' });
  first(other).run = 'other';
  first(other).routing.at(-1).usage_model = 'synthetic/birch@0';
  assert.deepEqual(sinceEarlier(decisions, recheck.results, [other, base, passed, later]).filter((one) => one.run === candidate).map(({ earlier, verdict }) => [earlier, verdict]),
    [['base-1-hours-final-birch-script', 'product_failure'], ['later', 'pass']]);
});

test('a proposal keeps the earlier evidence and the replaced choice, and leaves the choices it was given alone', () => {
  const { data, change, results } = load('birch-2');
  const before = structuredClone(data.choices);
  const next = propose(data.choices, decide(data, change, results), results, 'birch-2').find((one) => one.case === 'hours-final');
  assert.deepEqual(next, { case: 'hours-final', current: 'birch-script', alternatives: ['alder-script'], dismissed: [], evidence: ['base', 'birch-2'] });
  assert.deepEqual(data.choices, before);
});

test('a proposal lists a batch as evidence only for a case that ran in it', () => {
  const { data, change, results } = load('birch-2');
  const next = propose(data.choices, decide(data, change, results), results, 'birch-2');
  assert.deepEqual(next.map((one) => [one.case, one.evidence]), [
    ['sign-up-note', ['base', 'birch-2']],
    ['hours-trial', ['base', 'birch-2']],
    ['hours-final', ['base', 'birch-2']],
    ['step-free-route', ['base']],
  ]);
});

test('records that contradict themselves are refused', (t) => {
  const refused = (file, edit, why) => {
    const copy = spoiled(t, file, edit);
    assert.throws(() => readResults(copy, 'birch-fast', readData(copy)), why);
  };
  refused('results/birch-fast/1.grades.json', (text) => text.replaceAll('"product_failure"', '"pass"'), /says pass with a failed check/);
  const first = (change) => edited(({ goals }) => change(goals[0].runs[0], goals[0]));
  refused('results/birch-fast/1.grades.json', first((one) => { one.verdict = 'passed'; }), /unknown verdict passed/);
  refused('results/birch-fast/1.grades.json', first((one) => { one.verdict = 'product_failure'; }), /says product_failure with every check passed/);
  refused('results/birch-fast/1.grades.json', first((one) => { one.verdict = 'product_failure'; one.checks[0].outcome = 'fault'; }), /says product_failure with a check that could not run/);
  refused('results/birch-fast/1.grades.json', first((one) => { one.review.grade = 99; }), /grade outside 1 to 4/);
  refused('results/birch-fast/1.grades.json', first((_, goal) => { goal.goal = 'other'; }), /is of other, which is not a case/);
  refused('results/birch-fast/runs.json', edited(({ runs }) => { delete runs[Object.keys(runs)[0]]; }), /is graded and not in runs.json/);
  refused('results/birch-fast/runs.json', edited(({ runs }) => { Object.values(runs)[0].setup = 'brich-script'; }), /names the setup brich-script, which is not in choices.json/);
  refused('results/birch-fast/runs.json', edited(({ runs }) => { runs['birch-fast-1-hours-final-birch-script'].setup = 'birch-note'; }), /names the setup birch-note, which is not a choice for hours-final/);
  refused('results/birch-fast/runs.json', edited(({ runs }) => { Object.values(runs)[0].artifacts = []; }), /says pass and delivered no file/);
  refused('results/birch-fast/1.grades.json', (text) => text.replace('The midday break', 'synthetic/birch: the midday break'), /not blind/);
  refused('results/artifacts/hours-no-break.mjs', (text) => `${text}\n`, /is not the file/);
  refused('set/materials/opening-hours.json', (text) => text.replace('12:30', '12:00'), /raise its version/);
  refused('set/checks/hours.mjs', (text) => text.replace("['wed', '12:45', false], ", ''), /raise its version/);
});

test('a change may repeat a field that stays the same beside one that changes', (t) => {
  const copy = spoiled(t, 'results/birch-2/change.json', edited(({ items }) => { items['synthetic/birch'].capabilities = ['text']; }));
  assert.doesNotThrow(() => readChange(copy, 'birch-2', readData(copy)));
});

test('a dismissed approach may run its small trial without being a choice for it', (t) => {
  const copy = spoiled(t, 'choices.json', edited(({ choices }) => {
    Object.assign(choices.find((one) => one.case === 'hours-trial'), { current: 'alder-script', alternatives: ['alder-table'] });
  }));
  assert.doesNotThrow(() => readResults(copy, 'birch-2', readData(copy)));
});

test('a setup with a kit that its case does not allow is refused', (t) => {
  const copy = spoiled(t, 'choices.json', edited(({ choices }) => choices[0].alternatives.push('birch-script')));
  assert.throws(() => readData(copy), /birch-script uses script-kit, which sign-up-note does not allow/);
});

test('a recorded run without a grade is refused, so a bad result cannot be left out', (t) => {
  const copy = spoiled(t, 'results/birch-fast/2.grades.json', edited(({ goals }) => goals[0].runs.pop()));
  assert.throws(() => readResults(copy, 'birch-fast', readData(copy)), /not graded: birch-fast-2-hours-final-birch-script/);
});

test('one run graded in two passes is refused', (t) => {
  const first = JSON.parse(readFileSync(join(root, 'results/birch-2/1.grades.json'), 'utf8'));
  const copy = spoiled(t, 'results/birch-2/2.grades.json', edited((grades) => { grades.goals = first.goals; }));
  assert.throws(() => readResults(copy, 'birch-2', readData(copy)), /is graded twice/);
});

test('a case edited under the same version is refused once a recorded run of that version is read', () => {
  const data = readData(root);
  const read = () => readResults(root, 'base', data);
  const kase = data.cases['sign-up-note'];
  for (const part of ['input', 'test']) {
    const before = kase[part];
    kase[part] = 'edited';
    assert.throws(read, /sign-up-note changed since run base-1-sign-up-note-alder-note of the same version/);
    kase.version = 2;
    assert.doesNotThrow(read, 'a run of an earlier version stays readable');
    Object.assign(kase, { version: 1, [part]: before });
  }
  kase.version = 0;
  assert.throws(read, /is of version 1 of sign-up-note, which is at version 0/);
});

test('a pass without a check, or without a mark for each done-when item, is refused', (t) => {
  for (const spoil of [(one) => { one.checks = []; }, (one) => { one.review.items = []; }, (one) => { one.review.items.pop(); }]) {
    const copy = spoiled(t, 'results/birch-2/2.grades.json', edited((grades) => spoil(grades.goals[0].runs[0])));
    assert.throws(() => readResults(copy, 'birch-2', readData(copy)), /says pass without a check, or without a mark/);
  }
});

test('planning and deciding write nothing, start nothing and reach no network', () => {
  const trap = `data:text/javascript,${encodeURIComponent(
    "import net from 'node:net'; net.Socket.prototype.connect = () => { process.stderr.write('NETWORK'); process.exit(97); };")}`;
  const caged = (...args) => spawnSync(process.execPath, ['--permission', `--allow-fs-read=${root}`, '--import', trap, ...args], { encoding: 'utf8', env: {} });
  // The cage itself must hold, or a clean run below would mean nothing.
  assert.equal(caged('-e', "fetch('http://127.0.0.1:8099')").status, 97);
  assert.match(caged('-e', `require('fs').writeFileSync(${JSON.stringify(join(root, 'x'))}, '')`).stderr, /ERR_ACCESS_DENIED/);
  assert.match(caged('-e', "require('child_process').spawnSync('true')").stderr, /ERR_ACCESS_DENIED/);

  for (const batch of BATCHES) {
    for (const command of ['plan', 'decide']) {
      const { status, stderr, stdout } = caged(join(root, 'cli.mjs'), command, batch);
      assert.equal(status, 0, stderr);
      JSON.parse(stdout);
    }
  }
});
