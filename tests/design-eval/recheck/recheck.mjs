// Decides which recommendations a change of models or tools puts in doubt, and what the new evidence allows.
// Pure functions over plain data: nothing here reads a file, starts a run or calls a model.

const parts = (setup) => (setup.kit ? [setup.model, setup.kit] : [setup.model]);
const needs = (setup, kase) => [...kase.needs, ...(setup.representation ? kase.representations[setup.representation] : [])];
const pinned = (name, inventory) => (name ? `${name}@${inventory[name].version}` : null);

/** What keeps a setup from running a case with what is available now. */
export function missing(setup, kase, inventory) {
  const gone = parts(setup).filter((name) => !inventory[name].available);
  if (gone.length) return gone.map((name) => `${name} is unavailable`);
  const has = new Set(parts(setup).flatMap((name) => inventory[name].capabilities));
  return needs(setup, kase).filter((need) => !has.has(need)).map((need) => `no ${need}`);
}

/** How a change reaches a setup on a case. A capability counts only when the case needs it. */
function touched(setup, kase, before, after) {
  return parts(setup).flatMap((name) => {
    const [was, is] = [before[name], after[name]];
    const why = [];
    if (was.version !== is.version) why.push(`${name} ${was.version} -> ${is.version}`);
    if (was.available !== is.available) why.push(`${name} became ${is.available ? 'available' : 'unavailable'}`);
    for (const need of needs(setup, kase)) {
      const [had, has] = [was, is].map((item) => item.capabilities.includes(need));
      if (had !== has) why.push(`${name} ${has ? 'gained' : 'lost'} ${need}`);
    }
    return why;
  });
}

export function inventoryAfter(inventory, change) {
  const after = { ...inventory };
  for (const [name, fields] of Object.entries(change.items)) after[name] = { ...inventory[name], ...fields };
  return after;
}

/**
 * The comparisons a change calls for, and no others. A change to the current choice puts every candidate of its case
 * back in question. A change to a candidate reruns only that candidate, beside the current choice.
 */
export function affected({ choices, setups, cases, inventory }, change) {
  const after = inventoryAfter(inventory, change);
  return choices.flatMap((choice) => {
    const kase = cases[choice.case];
    const reach = (name) => touched(setups[name], kase, inventory, after);
    const whyCurrent = reach(choice.current);
    const against = missing(setups[choice.current], kase, after).length ? null : choice.current;
    return [...choice.alternatives, ...choice.dismissed].flatMap((setup) => {
      const why = [...new Set([...whyCurrent, ...reach(setup)])];
      if (!why.length) return [];
      const trial = choice.dismissed.includes(setup) ? kase.trial : null;
      return [{ case: choice.case, setup, against, trial, passes: kase.passes, why, missing: missing(setups[setup], kase, after) }];
    });
  });
}

/** Each model the gateway named for the last attempt of a part, not the one asked for. Null when no routing was recorded. */
function answered({ routing = [] }) {
  const last = new Map(routing.map((attempt) => [attempt.part, attempt.usage_model]));
  return [...new Set(last.values())].join(' and ') || null;
}

/** What a run really used. */
export const used = ({ graded, side }) => ({
  model: answered(graded),
  representation: side.representation,
  input: side.case.input,
  test: side.case.test,
  ...Object.fromEntries(Object.entries(side.started_runtime).map(([field, value]) => [`started_runtime.${field}`, value])),
});

/** Which of model, representation, input, test and the fields of started_runtime differ. A field left out equals null. */
export function differences(a, b) {
  const [one, two] = [used(a), used(b)];
  return Object.keys({ ...one, ...two }).filter((key) => (one[key] ?? null) !== (two[key] ?? null));
}

/** The kit belongs to the compared setup, and `setup` is a hash that also covers the kit and the branch. Neither is a tool version. */
const isTool = (key) => key.startsWith('started_runtime.') && !['started_runtime.kit', 'started_runtime.setup'].includes(key);

/** Why a run says nothing about a setup on the case as it is now, or null when it does. */
function refusal(run, setup, kase, inventory) {
  const is = used(run);
  if (is.input !== kase.input) return 'the input changed';
  if (is.test !== kase.test) return 'the test changed';
  const model = pinned(setup.model, inventory);
  if (is.model !== model) return `${is.model ?? 'no recorded model'} answered, not ${model}`;
  const kit = pinned(setup.kit, inventory);
  const { kit: ran } = run.side.started_runtime;
  if (ran !== kit) return `it used ${ran}, not ${kit}`;
  if (is.representation !== setup.representation) return `it worked from ${is.representation}, not ${setup.representation}`;
  return run.graded.verdict === 'scenario_fault' ? 'the check or the review could not run' : null;
}

/** A failed run is worth nothing however good it reads. Time and tokens are never looked at. */
const worth = ({ graded }) => (graded.verdict === 'pass' ? graded.review.grade : 0);

/**
 * The runs of `names` on a case, side by side in one blind pass, for each pass where all of them count. Every run of
 * another pass is listed with its verdict, so a failure stays visible.
 */
function evidence(caseId, names, { setups, cases }, inventory, results) {
  const counted = [];
  const ignored = [];
  for (const pass of results.passes) {
    const runs = names.map((name) => pass.filter((run) => run.graded_case === caseId && run.side.setup === name));
    if (runs.flat().length === 0) continue;
    const absent = names.find((_, i) => runs[i].length === 0);
    const judged = runs.flatMap((same, i) => same.map((run) => [run, same.length > 1
      ? `${names[i]} ran more than once in this pass`
      : refusal(run, setups[names[i]], cases[caseId], inventory)]));
    if (!absent && judged.every(([, why]) => why === null)) {
      counted.push(runs.flat());
      continue;
    }
    const beside = absent ? `${absent} has no run in this pass` : 'the run beside it does not count';
    ignored.push(...judged.map(([{ graded }, why]) => ({ run: graded.run, verdict: graded.verdict, why: why ?? beside })));
  }
  return { counted, ignored };
}

function judge(entry, data, inventory, results) {
  const { setup, against } = entry;
  // With the current choice gone there is nothing left to keep on the strength of a comparison.
  const stay = against ? 'keep' : 'unverified';
  const say = (outcome, because, runs = [], ignored = []) => ({
    setup, outcome, because, evidence: runs.map((run) => run.graded.run), ignored,
  });
  if (entry.missing.length) return say('unverified', entry.missing.join(', '));

  let tried = [];
  const ignored = [];
  if (entry.trial) {
    const trial = evidence(entry.trial, [setup], data, inventory, results);
    tried = trial.counted.flat();
    ignored.push(...trial.ignored);
    if (!tried.length) return say('unverified', `dismissed before, and its small trial ${entry.trial} has no result`, [], ignored);
    if (tried.some((run) => worth(run) === 0)) return say(stay, `the small trial ${entry.trial} failed again`, tried, ignored);
  }

  const { counted, ignored: uncounted } = evidence(entry.case, against ? [setup, against] : [setup], data, inventory, results);
  ignored.push(...uncounted);
  const runs = [...tried, ...counted.flat()];
  if (counted.length < entry.passes) {
    return say('unverified', `${counted.length} of ${entry.passes} needed passes count`, runs, ignored);
  }
  if (!against) {
    return counted.every(([run]) => worth(run) > 0)
      ? say('switch', 'the current choice cannot run and this one passes', runs, ignored)
      : say('unverified', 'the current choice cannot run and this one fails', runs, ignored);
  }
  const changed = [...new Set(counted.flatMap(([run, current]) => differences(current, run)))];
  const tools = changed.filter(isTool);
  if (tools.length) return { ...say('unverified', `the tools differ too: ${tools.join(', ')}`, runs, ignored), changed };
  const gains = counted.map(([run, current]) => Math.sign(worth(run) - worth(current)));
  const result = { ...say('keep', 'inconclusive', runs, ignored), changed };
  if (gains.every((gain) => gain > 0)) return { ...result, outcome: 'switch', because: 'better in every pass that counts' };
  if (gains.every((gain) => gain < 0)) return { ...result, because: 'worse in every pass that counts' };
  if (counted.flat().every((run) => worth(run) === 0)) return { ...result, because: 'inconclusive: both fail' };
  return result;
}

/** One decision per affected case: switch, keep or unverified. Only `switch` names a new choice. */
export function decide(data, change, results) {
  const inventory = inventoryAfter(data.inventory, change);
  const byCase = Map.groupBy(affected(data, change), (entry) => entry.case);
  return [...byCase].map(([id, entries]) => {
    const { current } = data.choices.find((choice) => choice.case === id);
    const candidates = entries.map((entry) => judge(entry, data, inventory, results));
    const decision = (outcome, choice, because, from) => ({
      case: id, outcome, choice, because, evidence: from.flatMap((candidate) => candidate.evidence), candidates,
    });
    const better = candidates.filter((candidate) => candidate.outcome === 'switch');
    if (better.length === 1) return decision('switch', better[0].setup, better[0].because, better);
    if (better.length > 1) {
      return decision('unverified', current, `compare ${better.map((c) => c.setup).join(' and ')} with each other first`, better);
    }
    const open = candidates.filter((candidate) => candidate.outcome === 'unverified');
    const from = open.length ? open : candidates;
    const because = from.map((candidate) => `${candidate.setup}: ${candidate.because}`).join('; ');
    return decision(open.length ? 'unverified' : 'keep', current, because, from);
  });
}

/** The runs that the decisions rest on. */
function countedRuns(decisions, results) {
  const wanted = new Set(decisions.flatMap((d) => d.candidates.flatMap((c) => c.evidence)));
  return results.passes.flat().filter((run) => wanted.has(run.graded.run));
}

/** What each counted run took. It is read after the decisions are made, and none of them sees it. */
export const resources = (decisions, results) => countedRuns(decisions, results)
  .map(({ graded: { run, tokens, seconds }, side: { setup } }) => ({ run, setup, tokens, seconds }));

/**
 * For each counted run, how the last earlier run of the same setup and case ended and what is different now.
 * Every other earlier failure on the same versions is listed too. The `setup` hash covers the branch and is no version.
 */
export function sinceEarlier(decisions, results, earlier) {
  const before = earlier.flatMap((batch) => batch.passes.flat());
  return countedRuns(decisions, results).flatMap((run) => {
    return before.filter((one) => one.graded_case === run.graded_case && one.side.setup === run.side.setup)
      .map((old) => ({ run: run.graded.run, earlier: old.graded.run, verdict: old.graded.verdict, changed: differences(old, run) }))
      .filter(({ verdict, changed }, i, all) => i === all.length - 1 || (verdict === 'product_failure' && changed.every((key) => key === 'started_runtime.setup')));
  });
}

/** The choices with the decisions applied, as a proposal. Earlier evidence stays, a batch joins it only with a run of the case, and a replaced choice stays a candidate. */
export function propose(choices, decisions, results, batch) {
  return choices.map((choice) => {
    const decision = decisions.find((one) => one.case === choice.case);
    if (!decision) return choice;
    const ran = results.passes.flat().some((run) => run.graded_case === choice.case);
    const next = ran ? { ...choice, evidence: [...choice.evidence, batch] } : choice;
    if (decision.outcome !== 'switch') return next;
    const others = (names) => names.filter((name) => name !== decision.choice);
    return { ...next, current: decision.choice, alternatives: [...others(choice.alternatives), choice.current], dismissed: others(choice.dismissed) };
  });
}
