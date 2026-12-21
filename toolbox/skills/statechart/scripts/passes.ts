import {
  type Answers, append, type Arrow, type Bug, byText, type Chart, type ChartState, type ChartStep,
  comboAt, type Condition, count, defaultState, findLoop, findTrace, type Graph, hasRule,
  type Hidden, holds, isRecord, key, type Labels, type Lasso, list, loopOf, type Mark, must,
  type Past, pastState, type PathStep, type Region, type Rule, ruleKey, seqOf, type Shape, sortBy,
  type State, stateKey, stateText, type Step, type Story, type Trace, type TraceState, tupleKey,
  unkey, type Value, valuesOf, type Vars, type View, type Walk,
} from "./ir.ts";

export const finder = (graph: Graph, names: string[]) => {
  let ids: Map<string, string> | undefined;
  const find = (values: Value[]) => {
    if (!ids) { ids = new Map(); for (const [id, s] of graph.states) if (!s.excluded) ids.set(stateKey(valuesOf(s.vars, names)), id); }
    return ids.get(stateKey(values));
  };
  find.add = (id: string, values: Value[]) => ids?.set(stateKey(values), id);
  return find;
};
export function mark(graph: Graph, marks: Iterable<Mark>, names: string[], rules: Rule[], find = finder(graph, names)) {
  const byName = new Map(rules.map((r) => [r.name, r])), past: Past = new Map();
  for (const { values, broken } of marks) {
    const id = find(values), state = id === undefined ? undefined : graph.states.get(id);
    for (const name of broken) { const rule = must(byName, name); if (state) state.breaks.push(rule); else past.set(stateKey(values), (past.get(stateKey(values)) ?? new Set()).add(rule)); }
  }
  return past;
}
export function deadEnds(graph: Graph, rule: Rule) {
  const from = new Set(graph.steps.map((t) => t.from));
  for (const [id, s] of graph.states) if (!s.past && !from.has(id)) s.breaks.push(rule);
}
export function addPast(graph: Graph, counterexample: TraceState[], names: string[], rule: Rule, past: Past, excludes: boolean, find = finder(graph, names)) {
  const trace = findTrace(counterexample, names, rule, find), end = trace.length - 1, from = trace[end - 1]?.id, action = trace[end].action;
  const taken = (to: string | undefined) => graph.steps.some((t) => t.from === from && t.to === to && t.action === action);
  let to = trace[end].id; const reached = to === undefined ? undefined : graph.states.get(to);
  const excluded = excludes && reached !== undefined && end > 0 && !reached.past && !taken(to);
  if (excluded) to = `past ${to} ${action} ${from}`; to ??= `past ${graph.states.size}`;
  let last = graph.states.get(to);
  if (!last) { last = pastState(trace[end].vars, end === 0, excluded ? reached.breaks : (past.get(stateKey(trace[end].values)) ?? []), excluded); graph.states.set(to, last); if (!excluded) find.add(to, trace[end].values); }
  if (!hasRule(last.breaks, rule)) last.breaks.push(rule);
  (last.ends ??= []).push(rule);
  if (from !== undefined && last.past && !taken(to)) graph.steps.push({ from, to, action });
}
export function lasso(graph: Graph, trace: Trace, names: string[], find = finder(graph, names)): Lasso | undefined {
  const { seq, loop } = findLoop(trace, names, find), start = seq[0]?.id;
  if (start === undefined) return undefined;
  const out = new Map<string | undefined, Step[]>(); for (const s of seq) out.set(s.id, []); for (const t of graph.steps) out.get(t.from)?.push(t);
  const route: PathStep[] = [];
  for (let i = 1; i < seq.length; i++) {
    const step = (out.get(seq[i - 1].id) ?? []).find((t) => t.to === seq[i].id && t.action === seq[i].action);
    if (!step) return undefined;
    route.push({ action: step.action, state: step.to, step });
  }
  return { start, path: route, loop, stutters: loop === seq.length - 1 };
}
export function pathGraph(names: string[]) {
  const graph: Graph = { states: new Map(), steps: [] }, ids = new Map<string, string>(), taken = new Map<string, Step>();
  const idOf = (vars: Vars | undefined, start: boolean) => {
    if (!vars) throw new Error("TLC's trace has a state with no values.");
    const k = stateKey(names.map((name) => vars[name])); let id = ids.get(k);
    if (id === undefined) { ids.set(k, (id = String(ids.size))); graph.states.set(id, { vars, start, breaks: [] }); } else if (start) must(graph.states, id).start = true;
    return id;
  };
  const route = (seq: { action: string; vars: Vars | undefined }[]) => {
    const start = idOf(seq[0].vars, true), path: PathStep[] = []; let from = start;
    for (let i = 1; i < seq.length; i++) {
      const { action } = seq[i], to = idOf(seq[i].vars, false), k = `${from} ${to} ${action}`;
      let step = taken.get(k); if (!step) { taken.set(k, (step = { from, to, action })); graph.steps.push(step); }
      path.push({ action, state: to, step }); from = to;
    }
    return { start, path };
  };
  return {
    graph,
    bug: (rule: Rule, trace: TraceState[]): Bug => {
      if (!trace.length) throw new Error(`TLC's trace for ${rule.name} has no states.`);
      const bug = { rule, ...route(trace) }, end = must(graph.states, bug.path.at(-1)?.state ?? bug.start);
      if (!hasRule(end.breaks, rule)) end.breaks.push(rule);
      return bug;
    },
    lasso: ({ seq, loop }: Trace): Lasso | undefined => (seq.length ? { ...route(seq), loop, stutters: loop === seq.length - 1 } : undefined),
  };
}
export function walk(graph: Graph): Walk {
  const ids: string[] = [], states: State[] = [], nameOf: string[] = [], starts: number[] = [], unique = new Set<string>();
  for (const [id, s] of graph.states) { const name = defaultState(s.vars); if (s.start) starts.push(ids.length); ids.push(id); states.push(s); nameOf.push(name); unique.add(name); }
  const names = [...unique].sort(byText), rankOf = new Map(names.map((nm, i) => [nm, i])), n = ids.length, index = new Map<string, number>(), nameRank = new Int32Array(n);
  for (let i = 0; i < n; i++) { index.set(ids[i], i); nameRank[i] = must(rankOf, nameOf[i]); }
  const m = graph.steps.length, from = new Int32Array(m), to = new Int32Array(m), action = new Int32Array(m), actions = new Map<string, number>();
  for (let j = 0; j < m; j++) { const t = graph.steps[j]; from[j] = must(index, t.from); to[j] = must(index, t.to); action[j] = actions.get(t.action) ?? (actions.set(t.action, actions.size), actions.size - 1); }
  const actionRank = new Int32Array(actions.size), toName = new Int32Array(m);
  for (const [i, a] of [...actions.keys()].sort(byText).entries()) actionRank[must(actions, a)] = i;
  for (let j = 0; j < m; j++) { action[j] = actionRank[action[j]]; toName[j] = nameRank[to[j]]; }
  const first = new Int32Array(n + 1);
  for (let j = 0; j < m; j++) first[from[j] + 1]++; for (let i = 0; i < n; i++) first[i + 1] += first[i];
  const fill = first.slice(0, n), next = new Int32Array(m);
  for (const j of sortBy(count(m), [action, toName])) next[fill[from[j]]++] = j;
  starts.sort((a, b) => nameRank[a] - nameRank[b]);
  const depth = new Int32Array(n).fill(-1), via = new Int32Array(n).fill(-1), reached = new Int32Array(n);
  let size = 0; for (const s of starts) { depth[s] = 0; reached[size++] = s; }
  for (let q = 0; q < size; q++) {
    const s = reached[q];
    for (let e = first[s]; e < first[s + 1]; e++) { const t = to[next[e]]; if (depth[t] < 0) { depth[t] = depth[s] + 1; via[t] = next[e]; reached[size++] = t; } }
  }
  return { ids, states, index, nameOf, nameRank, from, to, action, depth, via, reached: reached.subarray(0, size), starts };
}
export function drawOrder({ depth, nameRank }: Walk) {
  const n = depth.length; let deepest = 0; for (let i = 0; i < n; i++) if (depth[i] > deepest) deepest = depth[i];
  const order = sortBy(count(n), [depth.map((d) => (d < 0 ? deepest + 1 : d)), nameRank]), rank = new Int32Array(n);
  for (let p = 0; p < n; p++) rank[order[p]] = p;
  return { order, rank };
}
export function bugs(graph: Graph, { ids, from, via, reached }: Walk = walk(graph)) {
  const ends = new Map<string, string>(), first = new Map<string, { rule: Rule; i: number }>();
  for (const [id, s] of graph.states) for (const rule of s.ends ?? []) ends.set(ruleKey(rule), id);
  for (const i of reached) {
    const s = must(graph.states, ids[i]);
    for (const rule of s.past ? s.ends : s.breaks) { const k = ruleKey(rule); if (!first.has(k) && (ends.get(k) ?? ids[i]) === ids[i]) first.set(k, { rule, i }); }
  }
  return [...first.values()].map(({ rule, i }) => {
    const path: PathStep[] = []; let start = i;
    for (let j: number; (j = via[start]) >= 0; start = from[j]) { const step = graph.steps[j]; path.unshift({ action: step.action, state: step.to, step }); }
    return { rule, start: ids[start], path } satisfies Bug;
  });
}
const isLabel = (l: unknown): l is string => typeof l === "string" && l !== "" && !/\bundefined\b|\bNaN\b|\[object Object\]/.test(l);
const shapeOf = (shape: unknown, vars: Vars): Shape => {
  function fail(): never { throw new Error(`The view's state() returned ${JSON.stringify(shape) ?? "undefined"} for the state ${stateText(vars)}. Return a string, an array of strings, or an object of those.`); }
  const path = (p: unknown) => { const labels: string[] = []; for (const l of [p].flat()) { if (!isLabel(l)) fail(); labels.push(l); } return labels.length ? labels : fail(); };
  const regions: [string, unknown][] = isRecord(shape) ? Object.entries(shape) : [["", shape]];
  return regions.length ? Object.fromEntries(regions.map(([k, v]) => [k, path(v)])) : fail();
};
function unlabeled(action: string, before: Vars, after: Vars, bug: { rule: Rule; loop?: number }): never {
  const changed = Object.keys(after).filter((k) => key(before[k]) !== key(after[k]));
  throw new Error(`The view's step() returned null for the step ${action} that changes ${changed.join(", ") || "nothing"}. It is on the path to the ${bug.rule.name} bug${bug.loop === undefined ? "" : " or leaves its loop"}, so label it.`);
}
export function ask(graph: Graph, { states: tla, nameOf, from, to }: Walk, view: View): Answers {
  const n = nameOf.length, m = from.length, shapes = new Array<Shape>(n);
  for (let i = 0; i < n; i++) shapes[i] = shapeOf(view.state ? view.state(tla[i].vars) : nameOf[i], tla[i].vars);
  const names = Object.keys(shapes[0] ?? { "": [] }), regionsKey = tupleKey(names);
  for (let i = 0; i < n; i++) if (tupleKey(Object.keys(shapes[i])) !== regionsKey)
    throw new Error(`The view's state() returned the regions ${names.join(", ")} for one state and ${Object.keys(shapes[i]).join(", ")} for the state ${stateText(tla[i].vars)}. Return the same regions for every state.`);
  const labels = new Array<string | Hidden>(m);
  for (let j = 0; j < m; j++) {
    const { action } = graph.steps[j], label = (view.step ?? ((a: string) => a))(action, tla[from[j]].vars, tla[to[j]].vars);
    if (label !== null && !isLabel(label)) throw new Error(`The view's step() returned ${JSON.stringify(label) ?? "undefined"} for the step ${action}.`);
    labels[j] = label;
  }
  const groups = new Array<unknown>(n), asked = new Uint8Array(n);
  return { names, shapes, labels, group: (i: number) => { if (view.group && !asked[i]) { groups[i] = view.group(tla[i].vars); asked[i] = 1; } return groups[i]; } };
}
export const asParents = ({ states: tla }: Walk, { names, shapes, labels, group }: Answers): Answers => ({
  names: [""], shapes: shapes.map((s, i) => shapeOf(names.flatMap((n) => s[n].map((p) => `${n} ${p}`)), tla[i].vars)), labels, group,
});
export function labelGraph(graph: Graph, { index, from, to, action }: Walk, answers: Answers, rank: Int32Array, found: Bug[]): Labels {
  const { names, shapes, labels: stepLabels } = answers, n = shapes.length, m = stepLabels.length, R = names.length, onPath = new Set<Step>();
  for (const b of found) for (const p of b.path) onPath.add(p.step);
  const pathStepIndex = new Map<Step, number>();
  if (onPath.size) for (let j = 0; j < m; j++) if (onPath.has(graph.steps[j])) pathStepIndex.set(graph.steps[j], j);
  const keys: string[][] = [], kinds: Int32Array[] = [], sizes: number[] = [];
  for (const name of names) {
    const keyArr = new Array<string>(n), kind = new Int32Array(n), tops = new Map<string, number>(), nested = new Map<string, number>(), keyOf: string[] = [];
    for (let i = 0; i < n; i++) {
      const path = shapes[i][name], top = path.length === 1, seen = top ? tops : nested, k = top ? path[0] : tupleKey(path);
      let c = seen.get(k); if (c === undefined) { seen.set(k, (c = keyOf.length)); keyOf.push(top ? tupleKey(path) : k); }
      keyArr[i] = keyOf[c]; kind[i] = c;
    }
    keys.push(keyArr); kinds.push(kind); sizes.push(keyOf.length);
  }
  for (const b of found) {
    let t = b.path.find((p) => stepLabels[must(pathStepIndex, p.step)] === null)?.step;
    if (!t) { const inLoop = loopOf(b, index); if (inLoop.size) for (let j = 0; j < m; j++) if (inLoop.has(from[j]) && !inLoop.has(to[j]) && stepLabels[j] === null) { t = graph.steps[j]; break; } }
    if (t) unlabeled(t.action, must(graph.states, t.from).vars, must(graph.states, t.to).vars, b);
  }
  const drawn: number[] = [], drawnLabels = new Array<string>(m), fromRank = new Int32Array(m), toRank = new Int32Array(m);
  for (let j = 0; j < m; j++) { const label = stepLabels[j]; if (label !== null) { drawn.push(j); drawnLabels[j] = label; } fromRank[j] = rank[from[j]]; toRank[j] = rank[to[j]]; }
  const sorted = sortBy(Int32Array.from(drawn), [fromRank, toRank, action]), pathSteps = new Uint8Array(m);
  for (const j of pathStepIndex.values()) pathSteps[j] = 1;
  const byLabel = new Map<string, { changed: Uint8Array; sets: Set<string> }>();
  if (R > 1) for (const j of sorted) {
    let entry = byLabel.get(drawnLabels[j]); if (!entry) byLabel.set(drawnLabels[j], (entry = { changed: new Uint8Array(R), sets: new Set() }));
    const changed: string[] = [];
    for (let r = 0; r < R; r++) if (kinds[r][from[j]] !== kinds[r][to[j]]) { changed.push(names[r]); entry.changed[r] = 1; }
    if (changed.length > 1) entry.sets.add(list(changed));
  }
  const together = new Set<string>(), notes: string[] = [];
  for (const [text, { changed: mask, sets }] of byLabel) {
    if (sets.size) together.add(text);
    const changed = names.filter((_, r) => mask[r]); if (changed.length < 2) continue;
    const s = [...sets];
    notes.push(together.has(text) ? `The step ${text} changes ${s.length > 1 ? `${s.join(", or ")},` : s[0]} at the same time.` : `The step ${text} changes only one of ${list(changed)} at a time.`);
  }
  return { ...answers, drawnLabels, keys, kinds, sizes, sorted, pathStepIndex, pathSteps, together, notes };
}
export const storiesOf = (graph: Graph, found: Bug[], { index }: Walk, { shapes, drawnLabels, pathStepIndex }: Labels) => {
  const stories = new Map<Bug, Story>();
  for (const bug of found) {
    const story: Story = [{ state: shapes[must(index, bug.start)] }]; let from = bug.start;
    for (const p of bug.path) {
      const step = drawnLabels[must(pathStepIndex, p.step)];
      if (step === null) unlabeled(p.action, must(graph.states, from).vars, must(graph.states, p.state).vars, bug);
      story.push({ step, state: shapes[must(index, p.state)] }); from = p.state;
    }
    stories.set(bug, story);
  }
  return stories;
};
const anyRest: Condition = { kind: "and", otherKeys: [] };
type RegionMove = { f: number; t: number; text: string; group: number[]; other: RegionMove | undefined };
export function drawRegions(
  { states: tla, index, from, to }: Walk,
  { names, shapes, drawnLabels, group, keys, kinds, sizes, sorted, pathSteps, notes }: Labels,
  order: Int32Array, found: Bug[], view: View,
): Chart {
  const n = shapes.length, m = drawnLabels.length, R = names.length, lead = new Uint8Array(n), looped = new Uint8Array(n);
  for (const b of found) { for (const i of seqOf(b, index).slice(0, b.loop)) lead[i] = 1; for (const i of loopOf(b, index)) looped[i] = 1; }
  const loop = (j: number) => R === 1 && pathSteps[j] === 1, stays = (j: number) => kinds.every((k) => k[from[j]] === k[to[j]]);
  let inside = 0; for (const j of sorted) if (stays(j) && !loop(j)) inside++;
  const comboOf = R === 1 ? (i: number) => kinds[0][i] : (i: number) => kinds.map((k) => k[i]).join(",");
  const dirty = new Map<number | string, number>(), clean = new Uint8Array(n);
  for (const i of order) if (tla[i].breaks.length && !dirty.has(comboOf(i))) dirty.set(comboOf(i), i);
  if (dirty.size) for (let i = 0; i < n; i++) clean[i] = dirty.has(comboOf(i)) ? 0 : 1; else clean.fill(1);
  const regions: Region[] = [], objects: ChartState[][] = [];
  for (const [r, name] of names.entries()) {
    const rKey = keys[r], kind = kinds[r], states = new Map<string, ChartState>(), objectOf = new Array<ChartState>(sizes[r]), keyOf = new Array<string>(sizes[r]), position = new Int32Array(sizes[r]);
    for (const i of order) {
      const s = tla[i]; let o = objectOf[kind[i]];
      if (!o) { o = { path: shapes[i][name], start: false, members: [], works: false, lead: false, repeats: false, breaks: [], group: undefined }; objectOf[kind[i]] = o; keyOf[kind[i]] = rKey[i]; position[kind[i]] = states.size; states.set(rKey[i], o); }
      o.start ||= s.start; o.works ||= clean[i] === 1; o.lead ||= lead[i] === 1; o.repeats ||= looped[i] === 1; o.members.push(i);
    }
    const parents = new Set<string>(); for (const s of states.values()) for (let i = 1; i < s.path.length; i++) parents.add(tupleKey(s.path.slice(0, i)));
    for (const s of states.values()) {
      if (parents.size && parents.has(tupleKey(s.path))) throw new Error(`The view's state() returned ${s.path.join(" / ")} both as a state and as a parent state${name ? ` in ${name}` : ""}. Give that state a child name of its own.`);
      const rules = new Map<string, Rule>(); for (const i of s.members) for (const rule of tla[i].breaks) rules.set(ruleKey(rule), rule);
      s.breaks = [...rules.values()].sort((a, b) => byText(a.name, b.name) || byText(a.kind, b.kind)).map((rule) => ({ rule, always: s.members.every((i) => hasRule(tla[i].breaks, rule)) }));
      const groups = new Set(s.members.map(group)); s.group = groups.size === 1 ? [...groups][0] : undefined;
    }
    const others = Array.from({ length: R }, (_, o) => o).filter((o) => o !== r), tuple = (i: number) => others.map((o) => keys[o][i]), two = others.length === 1;
    const words = (vs: Iterable<string>) => [...vs].map((v) => unkey(v).join(" / ")).sort(byText).join(two ? " or " : ", ");
    const is = (o: number, vs: Set<string>) => (two ? `when ${words(vs)}` : `${names[o]} is ${vs.size > 1 ? "one of " : ""}${words(vs)}`);
    const isNot = (o: number, vs: string[]) => (two ? `unless ${words(vs)}` : `${names[o]} is ${vs.length > 1 ? "none of" : "not"} ${words(vs)}`);
    const moves: RegionMove[] = [], pairs = new Map<number, RegionMove>(), size = sizes[r];
    for (const j of sorted) {
      const f = kind[from[j]], t = kind[to[j]]; if (f === t && !loop(j)) continue;
      const text = drawnLabels[j], pair = position[f] * size + position[t]; let move = pairs.get(pair);
      while (move && move.text !== text) move = move.other;
      if (!move) { move = { f, t, text, group: [], other: pairs.get(pair) }; pairs.set(pair, move); moves.push(move); }
      if (R > 1) move.group.push(j);
    }
    const tuplesAt = new Map<number, number[]>(), seenAt = new Map<number, string[][]>();
    if (R > 1) for (const i of order) append(tuplesAt, kind[i], i);
    const arrows: Arrow[] = moves.map((move) => {
      const fromKey = keyOf[move.f], toKey = keyOf[move.t];
      if (R === 1) return { from: fromKey, to: toKey, label: move.text, condition: anyRest, when: undefined };
      const ok = new Set(move.group.map((j) => tupleKey(tuple(from[j])))), takes = (t: string[]) => ok.has(tupleKey(t));
      let seen = seenAt.get(move.f);
      if (!seen) { seen = []; const seenKeys = new Set<string>(); for (const i of must(tuplesAt, move.f)) { const t = tuple(i), k = tupleKey(t); if (!seenKeys.has(k)) { seenKeys.add(k); seen.push(t); } } seenAt.set(move.f, seen); }
      const all: Set<string>[] = [], and: Set<string>[] = [], or: Set<string>[] = [];
      for (let j = 0; j < others.length; j++) {
        const values = new Set<string>(), taken = new Set<string>(), untaken = new Set<string>();
        for (const t of seen) { values.add(t[j]); (takes(t) ? taken : untaken).add(t[j]); }
        all.push(values); and.push(taken); or.push(new Set([...values].filter((v) => !untaken.has(v))));
      }
      const fits = (condition: Condition) => seen!.every((t) => holds(condition, t) === takes(t));
      const andHolds: Condition = { kind: "and", otherKeys: and }, orHolds: Condition = { kind: "or", otherKeys: or };
      if (fits(andHolds)) {
        const parts: string[] = [];
        for (let j = 0; j < others.length; j++) { const no = [...all[j]].filter((v) => !and[j].has(v)); if (no.length) parts.push(and[j].size <= no.length ? is(others[j], and[j]) : isNot(others[j], no)); }
        return { from: fromKey, to: toKey, label: move.text, condition: andHolds, when: parts.length ? (two ? parts[0] : `when ${parts.join(" and ")}`) : undefined };
      }
      if (fits(orHolds)) return { from: fromKey, to: toKey, label: move.text, condition: orHolds, when: `when ${others.map((o, j) => (or[j].size ? is(o, or[j]) : "")).filter(Boolean).join(" or ")}` };
      return { from: fromKey, to: toKey, label: move.text, condition: { kind: "tuples", otherTuples: ok } };
    });
    regions.push({ name, states: [...states.values()], steps: arrows.map((a, k) => ({ from: objectOf[moves[k].f].path, to: objectOf[moves[k].t].path, label: a.label, when: a.label.endsWith("]") ? undefined : a.when })), arrows });
    objects.push(objectOf);
  }
  const hidden: ChartState[][] = [];
  for (const i of dirty.values()) { const ps = Array.from({ length: R }, (_, r) => objects[r][kinds[r][i]]); if (ps.every((s) => s.works)) hidden.push(ps); }
  for (const ps of hidden) for (const s of ps) s.works = false;
  return { title: view.title, regions, notes, inside, quiet: m - sorted.length, colors: view.colors ?? {}, paths: found.filter((b) => b.loop !== 0).map((b) => b.rule.name), loops: found.filter((b) => b.loop !== undefined).map((b) => b.rule.name) };
}
type Move = { from: string[]; text: string; to: string[] };
export function regionsLie(regions: Region[], { names, keys, sorted, drawnLabels, together }: Labels, { from, to, starts }: Walk, order: Int32Array) {
  if (names.length < 2) return undefined;
  const words = (c: string[]) => names.map((nm, i) => `${nm} ${unkey(c[i]).join(" / ")}`).join(", "), addMove = (moves: Map<string, Move>, m: Move) => moves.set(tupleKey([m.from, m.text, m.to]), m);
  let product: string[][] = [[]];
  for (const r of regions) product = product.flatMap((c) => r.states.filter((s) => s.start).map((s) => [...c, tupleKey(s.path)]));
  const realStarts = new Set(starts.map((i) => tupleKey(comboAt(keys, i))));
  for (const c of product) if (!realStarts.has(tupleKey(c))) return `The regions chart starts at ${words(c)}, where the model never starts.`;
  for (const [i, r] of regions.entries()) for (const a of r.arrows) if (a.condition.kind === "tuples") return `In ${names[i]}, ${a.label} from ${unkey(a.from).join(" / ")} depends on the other regions in a way that one "and" or "or" condition cannot say.`;
  const real = new Map<string, Move>(), combos = new Map<string, string[]>(), drawn = new Map<string, Move>();
  for (const j of sorted) { const before = comboAt(keys, from[j]), after = comboAt(keys, to[j]); if (tupleKey(before) !== tupleKey(after)) addMove(real, { from: before, text: drawnLabels[j], to: after }); }
  for (const i of order) { const c = comboAt(keys, i); combos.set(tupleKey(c), c); }
  for (const c of combos.values()) {
    const enabled = new Map<string, { i: number; a: Arrow }[]>();
    for (const [i, r] of regions.entries()) { const rest = c.filter((_, k) => k !== i); for (const a of r.arrows) if (a.from === c[i] && holds(a.condition, rest)) append(enabled, a.label, { i, a }); }
    for (const [text, items] of enabled) {
      let groups: { i: number; a: Arrow }[][] = [];
      if (together.has(text)) { const byRegion = new Map<number, { i: number; a: Arrow }[]>(); for (const m of items) append(byRegion, m.i, m); groups = [[]]; for (const opts of byRegion.values()) groups = groups.flatMap((g) => opts.map((m) => [...g, m])); }
      else groups = items.map((m) => [m]);
      for (const grp of groups) { const toC = [...c]; for (const { i, a } of grp) toC[i] = a.to; addMove(drawn, { from: c, text, to: toC }); }
    }
  }
  for (const [k, extra] of drawn) if (!real.has(k)) return `The regions chart lets ${words(extra.from)} go to ${words(extra.to)} by ${extra.text}, which the model never does.`;
  for (const [k, missing] of real) if (!drawn.has(k)) return `The model goes from ${words(missing.from)} to ${words(missing.to)} by ${missing.text}, which the regions chart cannot show.`;
  return undefined;
}
export function loopCheck({ regions, loops }: Chart, { names, keys, drawnLabels, sorted }: Labels, { index, from, to }: Walk, found: Bug[]) {
  const R = names.length, stepsFrom = new Map<number, number[]>(), arrowsFrom: Map<string, Arrow[]>[] = [];
  if (loops.length) { for (const j of sorted) append(stepsFrom, from[j], j); for (const { arrows } of regions) { const out = new Map<string, Arrow[]>(); for (const a of arrows) append(out, a.from, a); arrowsFrom.push(out); } }
  for (const b of found) {
    if (b.loop === undefined) continue;
    const inLoop = new Set<string>(), twinsOf = new Map<string, number[]>(), loopStates = loopOf(b, index);
    for (const i of loopStates) { const c = tupleKey(comboAt(keys, i)); inLoop.add(c); append(twinsOf, c, i); }
    for (const i of loopStates) {
      const twins = must(twinsOf, tupleKey(comboAt(keys, i)));
      for (const [r, name] of names.entries()) {
        const takes = (a: Arrow) => twins.some((s) => (stepsFrom.get(s) ?? []).some((j) => drawnLabels[j] === a.label && keys[r][to[j]] === a.to));
        const rest = Array.from({ length: R }, (_, o) => o).filter((o) => o !== r).map((o) => keys[o][i]);
        for (const a of arrowsFrom[r].get(keys[r][i]) ?? []) {
          if (!holds(a.condition, rest)) continue;
          const next = Array.from({ length: R }, (_, o) => (o === r ? a.to : keys[o][i]));
          if (!inLoop.has(tupleKey(next)) && !takes(a)) throw new Error(`The chart draws the step ${a.label} out of ${name ? `${name} ` : ""}${unkey(a.from).join(" / ")}, but the ${b.rule.name} loop cannot take it there. Show in a label what stops it.`);
        }
      }
    }
  }
}
export function liftToParents(states: ChartState[], steps: ChartStep[]) {
  const depths = new Map<string, number>(), leaves = new Map<string, number>();
  for (const s of states) for (let i = 1; i < s.path.length; i++) { const prefix = tupleKey(s.path.slice(0, i)); depths.set(prefix, i); leaves.set(prefix, (leaves.get(prefix) ?? 0) + 1); }
  if (!depths.size) return steps;
  const leaving = new Map<string, ChartStep[]>();
  for (const s of steps) { let same = 0; while (same < s.from.length && s.from[same] === s.to[same]) same++; for (let i = 1; i < s.from.length; i++) { if (i <= same && i < s.to.length) continue; const prefix = tupleKey(s.from.slice(0, i)); if (depths.has(prefix)) append(leaving, prefix, s); } }
  const removed = new Set<ChartStep>(), lifted: ChartStep[] = [];
  for (const [prefix] of [...depths].sort((a, b) => a[1] - b[1])) {
    const groups = new Map<string, ChartStep[]>(), under = must(leaves, prefix);
    for (const s of leaving.get(prefix) ?? []) if (!removed.has(s)) append(groups, tupleKey([s.label, s.when, s.to]), s);
    for (const grp of groups.values()) { if (under < 2 || grp.length < under) continue; for (const s of grp) removed.add(s); lifted.push({ ...grp[0], from: unkey(prefix) }); }
  }
  return [...steps.filter((s) => !removed.has(s)), ...lifted];
}
export function lift(chart: Chart): Chart {
  return {
    ...chart,
    regions: chart.regions.map((r) => {
      const known = new Map<string[], number>(); for (const s of r.states) known.set(s.path, known.size);
      let numbers: Map<string, number> | undefined;
      const pathIndex = (path: string[]) => {
        let i = known.get(path); if (i !== undefined) return i;
        if (!numbers) numbers = new Map(r.states.map((s, idx) => [tupleKey(s.path), idx]));
        const k = tupleKey(path); i = numbers.get(k); if (i === undefined) numbers.set(k, (i = numbers.size)); known.set(path, i); return i;
      };
      const merged = new Map<number | string, ChartStep>();
      for (const s of liftToParents(r.states, r.steps)) {
        const f = pathIndex(s.from), t = pathIndex(s.to), k = s.when === undefined && f < 2 ** 26 && t < 2 ** 26 ? f * 2 ** 26 + t : `${f},${t}:${s.when}`;
        const prior = merged.get(k); if (prior) prior.label += ` or ${s.label}`; else merged.set(k, { ...s });
      }
      return { ...r, steps: [...merged.values()] };
    }),
  };
}
