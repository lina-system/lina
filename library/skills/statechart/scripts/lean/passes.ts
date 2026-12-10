import {
  type Block, type BudgetedBlocks, type BudgetedLemmas, byId, byText, type CheckedLeanView,
  type Close, type Decl, type Doubt, doubtKey, type DoubtKind, type Drawn, edgeKey, type Event,
  type Facts, type FoldedEntry, type Goal, type GoalId, hasSubtreeMark, type Hyp, hypSig,
  isNativeAxiom, isStandardAxiom, isTypeBinder, type Lemma, LEMMA_NODES, type LemmaGraph,
  type LemmaSorry, type LemmaViewApplied, type LemmaViewInfo, mergeEdge, type Message, orderedNames,
  type Outside, PROOF_BLOCKS, type ProofTree, type RootBlock, type RootDrawn, type Script,
  shortName, sortedEdges, sortUnique, spanContainsPlace, spanSize, spanStrictlyInside, type Step,
  type StepId, type Through, type Trust, trustStatusOf,
} from "./ir.ts";

function bfsParents(graph: LemmaGraph): { parent: Map<string, string | undefined>; order: string[] } {
  const parent = new Map<string, string | undefined>([[graph.target, undefined]]), order = [graph.target];
  for (let i = 0; i < order.length; i++)
    for (const next of (graph.lemmas.get(order[i])?.to ?? []).map((e) => e.name).sort(byText))
      if (!parent.has(next)) { parent.set(next, order[i]); order.push(next); }
  return { parent, order };
}
export function contract(facts: Facts): LemmaGraph {
  const decls = new Map<string, Decl>(facts.decls.map((d) => [d.name, d])), outside = new Map<string, Outside>(facts.outside.map((o) => [o.name, o]));
  const rootDecl = decls.get(facts.target);
  if (!rootDecl) throw new Error(`Target declaration ${facts.target} is missing from decls.`);
  if (!rootDecl.visible) throw new Error(`Target declaration ${facts.target} must be visible in decls.`);
  const lemmas = new Map<string, Lemma>(), queue = [facts.target], queued = new Set([facts.target]);
  while (queue.length) {
    const name = queue.shift()!, decl = decls.get(name); if (!decl) continue;
    const to = new Map<string, Through>(), library = new Set<string>(), axioms = new Set<string>(), sorries: LemmaSorry[] = [], seenSorries = new Set<string>();
    const pushSorry = (entry: LemmaSorry, mod: string) => { const k = `${mod}\0${entry.in}\0${entry.synthetic}\0${entry.at ? `${entry.at.line}:${entry.at.column}` : ""}`; if (!seenSorries.has(k)) { seenSorries.add(k); sorries.push(entry); } };
    for (const s of decl.sorries) pushSorry({ in: s.in ?? decl.userName, synthetic: s.synthetic, at: s.at }, decl.module);
    if (decl.kind === "axiom") axioms.add(decl.name);
    const hiddenThrough = new Map<string, Through>(), hiddenSorries = new Set<string>(), outsideSorries = new Set<string>();
    const work: { ref: string; through: Through }[] = decl.uses.map((ref) => ({ ref, through: "proof" }));
    while (work.length) {
      const item = work.shift()!, sub = decls.get(item.ref);
      if (sub) {
        if (sub.visible) {
          if (sub.name !== decl.name) { mergeEdge(to, sub.name, item.through); if (!queued.has(sub.name)) { queued.add(sub.name); queue.push(sub.name); } }
        } else {
          const nextThrough: Through = item.through === "definition" || sub.isUserDef ? "definition" : "proof";
          if (!hiddenSorries.has(sub.name)) { hiddenSorries.add(sub.name); for (const s of sub.sorries) pushSorry({ in: s.in ?? (sub.isUserDef ? sub.userName : decl.userName), synthetic: s.synthetic, at: s.at }, sub.module); }
          const prev = hiddenThrough.get(sub.name);
          if (prev !== "proof" && prev !== nextThrough) { hiddenThrough.set(sub.name, nextThrough); for (const nextRef of sub.uses) work.push({ ref: nextRef, through: nextThrough }); }
        }
        continue;
      }
      const ext = outside.get(item.ref);
      if (ext) {
        if (ext.kind === "theorem") library.add(ext.name);
        for (const ax of ext.axioms) axioms.add(ax);
        if (ext.name !== "sorryAx" && ext.axioms.includes("sorryAx") && !outsideSorries.has(ext.name)) { outsideSorries.add(ext.name); pushSorry({ in: `${ext.name} (${ext.home})`, synthetic: false, at: undefined }, ext.home); }
      }
    }
    lemmas.set(name, { decl, to: sortedEdges(to), library: sortUnique(library), axioms: sortUnique(axioms), sorries });
  }
  const state = new Map<string, 1 | 2>(), stack: string[] = [];
  const visit = (nm: string) => {
    state.set(nm, 1); stack.push(nm);
    for (const edge of lemmas.get(nm)?.to ?? []) {
      const mk = state.get(edge.name); if (mk === 1) throw new Error(`Cycle in visible lemma graph: ${[...stack.slice(stack.indexOf(edge.name)), edge.name].join(" -> ")}.`);
      if (mk === undefined) visit(edge.name);
    }
    stack.pop(); state.set(nm, 2);
  };
  visit(facts.target);
  return { target: facts.target, lemmas, reducedEdges: 0 };
}
export function checkAxioms({ facts, graph }: { facts: Facts; graph: LemmaGraph }): void {
  const drawn = new Set<string>(), seen = new Set<string>(), stack = [graph.target];
  while (stack.length) {
    const nm = stack.pop()!; if (seen.has(nm)) continue; seen.add(nm);
    const lemma = graph.lemmas.get(nm); if (!lemma) continue;
    if (lemma.decl.kind === "axiom") drawn.add(lemma.decl.name);
    for (const ax of lemma.axioms) drawn.add(ax); for (const edge of lemma.to) stack.push(edge.name);
  }
  const expected = new Set(facts.axioms), missing = [...expected].filter((ax) => !drawn.has(ax)).sort(byText), extra = [...drawn].filter((ax) => !expected.has(ax)).sort(byText);
  if (missing.length || extra.length)
    throw new Error(`Axiom check failed for ${facts.target}: drawn lemma graph disagrees with Lean.collectAxioms (${[...(missing.length ? [`missing [${missing.join(", ")}]`] : []), ...(extra.length ? [`extra [${extra.join(", ")}]`] : [])].join("; ")}).`);
}
export function checkTree({ script, tree }: { script: Script; tree: ProofTree }): void {
  const goalById = byId(script.goals), parentOf = new Map<GoalId, GoalId | "root">(), visiting = new Set<GoalId>();
  const walk = (gid: GoalId, parent: GoalId | "root"): void => {
    const goal = goalById.get(gid);
    if (!goal) throw new Error(`Proof tree check failed: unknown goal ${gid}.`);
    if (goal.final === "gone") throw new Error(`Proof tree check failed: reachable goal ${gid} is gone in the root MetavarContext.`);
    if (visiting.has(gid)) throw new Error(`Proof tree check failed: cycle through goal ${gid}.`);
    const existing = parentOf.get(gid);
    if (existing !== undefined) throw new Error(`Proof tree check failed: goal ${gid} has multiple parents (${String(existing)} and ${String(parent)}).`);
    parentOf.set(gid, parent);
    const close = tree.closes.get(gid);
    if (close) {
      if (goal.final === "open") throw new Error(`Proof tree check failed: goal ${gid} is closed by step ${close.step} but remains open in the root MetavarContext.`);
      visiting.add(gid); for (const child of close.opens) walk(child, gid); visiting.delete(gid);
    } else if (goal.final === "assigned" && goal.closedBy === "proof")
      throw new Error(`Proof tree check failed: leaf goal ${gid} is proved in the root MetavarContext but has no closing step.`);
  };
  for (const root of tree.roots) walk(root.goal, "root");
}
const dedupeDoubts = (items: Iterable<Doubt>): Doubt[] => {
  const seen = new Map<string, Doubt>();
  for (const item of items) { const k = doubtKey(item); if (!seen.has(k)) seen.set(k, item); }
  return [...seen.entries()].sort(([a], [b]) => byText(a, b)).map(([, d]) => d);
};
export function analyzeTrust(graph: LemmaGraph): Trust {
  const own = new Map<string, Doubt[]>(), below = new Map<string, Doubt[]>();
  for (const [name, lemma] of graph.lemmas) {
    const out: Doubt[] = lemma.sorries.map((s) => ({ kind: s.synthetic ? "error" : "sorry", in: s.in, at: s.at }));
    for (const ax of lemma.axioms) {
      if (ax === "sorryAx") { if (!lemma.sorries.length) out.push({ kind: "sorry", in: lemma.decl.userName, at: undefined }); }
      else if (!isStandardAxiom(ax)) out.push({ kind: isNativeAxiom(ax) ? "native" : "axiom", name: ax });
    }
    own.set(name, dedupeDoubts(out));
  }
  const resolveBelow = (name: string): Doubt[] => {
    const cached = below.get(name); if (cached) return cached;
    const acc = [...(own.get(name) ?? [])]; for (const edge of graph.lemmas.get(name)?.to ?? []) acc.push(...resolveBelow(edge.name));
    const res = dedupeDoubts(acc); below.set(name, res); return res;
  };
  for (const name of graph.lemmas.keys()) resolveBelow(name);
  const { parent, order } = bfsParents(graph), seenPath = new Set<string>(), paths: { doubt: Doubt; path: string[] }[] = [];
  const pathTo = (node: string) => { const rev: string[] = []; for (let cur: string | undefined = node; cur !== undefined; cur = parent.get(cur)) rev.push(cur); return rev.reverse(); };
  for (const node of order) {
    const doubts = own.get(node) ?? []; if (!doubts.length) continue;
    const path = pathTo(node);
    for (const doubt of doubts) { const k = doubtKey(doubt); if (!seenPath.has(k)) { seenPath.add(k); paths.push({ doubt, path }); } }
  }
  paths.sort((a, b) => a.path.length - b.path.length || byText(doubtKey(a.doubt), doubtKey(b.doubt)));
  return { own, below, paths };
}
function unhideableReason(name: string, lemma: Lemma, target: string, trust: Trust): string | undefined {
  if (name === target) return "is the target theorem";
  const own = trust.own.get(name) ?? [];
  if (own.some((d) => d.kind === "error")) return "has a failing step";
  if (own.some((d) => d.kind === "sorry")) return "has an unproven gap (sorry)";
  if (own.some((d) => d.kind === "native")) return "uses unchecked native code";
  if (own.some((d) => d.kind === "axiom") || lemma.decl.kind === "axiom") return "is or uses a custom axiom";
  return (trust.below.get(name) ?? []).length ? "depends on an unproven gap or axiom" : undefined;
}
export function applyLemmaView({ graph, trust, view }: { graph: LemmaGraph; trust: Trust; view: CheckedLeanView | undefined }): LemmaViewApplied {
  const labels = new Map<string, string>(), groups = new Map<string, string | null>();
  if (!view || (!view.lemma && !view.group)) return { graph, labels, groups, hiddenCount: 0 };
  const hidden = new Set<string>(), ordered = orderedNames(graph.target, graph.lemmas.keys());
  for (const name of ordered) {
    const lemma = graph.lemmas.get(name); if (!lemma) continue;
    const info: LemmaViewInfo = {
      name, userName: lemma.decl.userName, shortName: shortName(lemma.decl.userName), kind: lemma.decl.kind,
      module: lemma.decl.module, line: lemma.decl.line, doc: lemma.decl.doc, statement: lemma.decl.statement,
      isTarget: name === graph.target, status: trustStatusOf({ own: trust.own.get(name) ?? [], below: trust.below.get(name) ?? [] }),
      axioms: [...lemma.axioms], library: [...lemma.library],
    };
    let groupFromLemma: string | undefined;
    if (view.lemma) {
      const answer = view.lemma(info);
      if (answer?.hide) {
        const reason = unhideableReason(name, lemma, graph.target, trust);
        if (reason !== undefined) throw new Error(`The view tried to hide ${lemma.decl.userName}, which ${reason}. A view can hide only clean supporting lemmas.`);
        hidden.add(name); continue;
      }
      if (answer && !answer.hide) { labels.set(name, answer.label); groupFromLemma = answer.group; }
    }
    if (groupFromLemma !== undefined) groups.set(name, groupFromLemma); else if (view.group) { const g = view.group(info); if (g !== undefined) groups.set(name, g); }
  }
  if (!hidden.size) return { graph, labels, groups, hiddenCount: 0 };
  const nextLemmas = new Map<string, Lemma>();
  for (const name of ordered) {
    if (hidden.has(name)) continue;
    const lemma = graph.lemmas.get(name); if (!lemma) continue;
    const to = new Map<string, Through>(), axioms = new Set(lemma.axioms), library = new Set(lemma.library);
    const seenHidden = new Map<string, Through>(), work = lemma.to.map((e) => ({ ref: e.name, through: e.through }));
    while (work.length) {
      const item = work.shift()!;
      if (hidden.has(item.ref)) {
        const prev = seenHidden.get(item.ref); if (prev === "proof" || prev === item.through) continue;
        seenHidden.set(item.ref, item.through); const sub = graph.lemmas.get(item.ref); if (!sub) continue;
        for (const ax of sub.axioms) axioms.add(ax); for (const lib of sub.library) library.add(lib);
        for (const edge of sub.to) work.push({ ref: edge.name, through: item.through === "definition" || edge.through === "definition" ? "definition" : "proof" });
      } else if (item.ref !== name) mergeEdge(to, item.ref, item.through);
    }
    nextLemmas.set(name, { ...lemma, to: sortedEdges(to), axioms: sortUnique(axioms), library: sortUnique(library) });
  }
  return { graph: { target: graph.target, lemmas: nextLemmas, reducedEdges: graph.reducedEdges }, labels, groups, hiddenCount: hidden.size };
}
export function reduceLemmas({ graph, trust }: { graph: LemmaGraph; trust: Trust }): LemmaGraph {
  const reachByKind = (kind: Through) => {
    const memo = new Map<string, Set<string>>();
    const visit = (nm: string): Set<string> => {
      const cached = memo.get(nm); if (cached) return cached; const out = new Set<string>();
      for (const edge of graph.lemmas.get(nm)?.to ?? []) { if (edge.through !== kind) continue; out.add(edge.name); for (const sub of visit(edge.name)) out.add(sub); }
      memo.set(nm, out); return out;
    };
    for (const nm of graph.lemmas.keys()) visit(nm); return memo;
  };
  const protectedEdges = new Set<string>(), reachProof = reachByKind("proof"), reachDef = reachByKind("definition");
  for (const e of trust.paths) for (let i = 0; i + 1 < e.path.length; i++) protectedEdges.add(edgeKey({ from: e.path[i], to: e.path[i + 1] }));
  const lemmas = new Map<string, Lemma>(); let reducedEdges = graph.reducedEdges;
  for (const [name, lemma] of graph.lemmas) {
    const kept: { name: string; through: Through }[] = [];
    for (const edge of lemma.to) {
      if (protectedEdges.has(edgeKey({ from: name, to: edge.name }))) { kept.push(edge); continue; }
      const reach = edge.through === "proof" ? reachProof : reachDef;
      if (lemma.to.some((o) => o.through === edge.through && o.name !== edge.name && reach.get(o.name)?.has(edge.name))) reducedEdges++; else kept.push(edge);
    }
    lemmas.set(name, { ...lemma, to: kept });
  }
  return { target: graph.target, lemmas, reducedEdges };
}
export function budgetLemmas({ graph, trust, limit = LEMMA_NODES }: { graph: LemmaGraph; trust: Trust; limit?: number }): BudgetedLemmas {
  const kept = new Set<string>([graph.target]), { parent } = bfsParents(graph);
  for (const e of trust.paths) for (const node of e.path) kept.add(node);
  for (const [name, ownDoubts] of trust.own) if (ownDoubts.length && parent.has(name)) for (let cur: string | undefined = name; cur !== undefined; cur = parent.get(cur)) kept.add(cur);
  let frontier = [graph.target]; const visited = new Set<string>([graph.target]);
  while (frontier.length && kept.size < limit) {
    const nextLevel = new Set<string>();
    for (const node of frontier) for (const edge of graph.lemmas.get(node)?.to ?? []) if (!visited.has(edge.name)) nextLevel.add(edge.name);
    const sorted = [...nextLevel].sort(byText);
    for (const node of sorted) { visited.add(node); if (kept.size < limit) kept.add(node); }
    frontier = sorted;
  }
  const hidden = new Map<string, number>();
  for (const node of kept) { const cutChildren = (graph.lemmas.get(node)?.to ?? []).filter((e) => !kept.has(e.name)).length; if (cutChildren > 0) hidden.set(node, cutChildren); }
  return { graph, kept, hidden, total: graph.lemmas.size, cut: Math.max(0, graph.lemmas.size - kept.size) };
}
const dedupeIds = (items: readonly GoalId[]): GoalId[] => [...new Set(items)];
export function attribute(script: Script): ProofTree {
  const goalById = byId(script.goals), rootSet = new Set<GoalId>(script.roots.map((r) => r.goal));
  const closes = new Map<GoalId, Close>(), notes: string[] = [], isGone = (id: GoalId) => goalById.get(id)?.final === "gone";
  const walk = (ev: Event): { closed: Set<GoalId>; opened: Set<GoalId>; entered: GoalId[] } => {
    const belowClosed = new Set<GoalId>(), belowOpened = new Set<GoalId>(), childEnteredRaw: GoalId[] = [];
    for (const child of ev.children) { const sub = walk(child); for (const g of sub.closed) belowClosed.add(g); for (const g of sub.opened) belowOpened.add(g); childEnteredRaw.push(...sub.entered); }
    const afterSet = new Set<GoalId>(ev.after); for (const g of ev.after) if (belowClosed.has(g)) { belowClosed.delete(g); closes.delete(g); }
    const childRoots = dedupeIds(childEnteredRaw).filter((g) => !belowOpened.has(g) && !isGone(g) && !afterSet.has(g));
    const assignedSet = new Set<GoalId>(ev.assigned), declaredSet = new Set<GoalId>(ev.declared), beforeRank = new Map<GoalId, number>();
    for (const [i, g] of ev.before.entries()) if (!beforeRank.has(g)) beforeRank.set(g, i);
    const reachMap = new Map<GoalId, GoalId[]>(ev.reach);
    const mine = dedupeIds(ev.assigned).filter((g) => !declaredSet.has(g) && !belowClosed.has(g) && !afterSet.has(g) && !isGone(g) && !(reachMap.get(g) ?? []).some(isGone))
      .sort((a, b) => (beforeRank.get(a) ?? Number.MAX_SAFE_INTEGER) - (beforeRank.get(b) ?? Number.MAX_SAFE_INTEGER));
    const mineSet = new Set<GoalId>(mine), openedNow = new Set<GoalId>();
    if (mine.length) {
      const poolRaw: GoalId[] = [...childRoots, ...ev.after]; for (const g of mine) { const rs = reachMap.get(g); if (rs) poolRaw.push(...rs); }
      const pool = dedupeIds(poolRaw).filter((c) => declaredSet.has(c) && !mineSet.has(c) && !rootSet.has(c) && !belowOpened.has(c) && !isGone(c));
      const claimed = new Set<GoalId>(), opensByGoal = new Map<GoalId, GoalId[]>();
      for (const g of mine) {
        const reach = reachMap.get(g), opens: GoalId[] = [], reachSet = reach !== undefined ? new Set<GoalId>(reach) : undefined;
        if (reachSet !== undefined || mine.length === 1) for (const c of pool) if (c !== g && !claimed.has(c) && (reachSet === undefined || reachSet.has(c))) { claimed.add(c); opens.push(c); }
        opensByGoal.set(g, opens);
      }
      const unclaimed = pool.filter((c) => !claimed.has(c));
      if (unclaimed.length) {
        const owner = mine[0], list = opensByGoal.get(owner) ?? [];
        for (const c of unclaimed) if (c !== owner) { claimed.add(c); list.push(c); }
        opensByGoal.set(owner, list);
        if (reachMap.size > 0 && mine.length > 1) notes.push(`Step ${ev.step} attached ${unclaimed.length} subgoal(s) via fallback to goal ${owner}.`);
      }
      for (const g of mine) { const opens = opensByGoal.get(g) ?? []; closes.set(g, { step: ev.step, opens }); for (const c of opens) openedNow.add(c); }
    }
    const closed = new Set<GoalId>(belowClosed); for (const g of mine) closed.add(g);
    const opened = new Set<GoalId>(belowOpened); for (const g of openedNow) opened.add(g);
    return { closed, opened, entered: dedupeIds([...mine, ...childRoots, ...ev.before]).filter((g) => !opened.has(g) && (assignedSet.has(g) || closed.has(g) || ev.before.includes(g))) };
  };
  for (const ev of script.events) walk(ev); return { roots: script.roots, closes, notes };
}
export function buildBlocks(tree: ProofTree): RootBlock[] {
  const buildFrom = (entry: GoalId): Block => {
    const steps: StepId[] = []; let cur = entry, into: Block[] = [];
    for (;;) { const close = tree.closes.get(cur); if (!close) break; steps.push(close.step); if (close.opens.length === 0) break; if (close.opens.length === 1) { cur = close.opens[0]; continue; } into = close.opens.map(buildFrom); break; }
    return { entry, steps, inlined: new Map(), errorLabel: undefined, last: cur, into, marks: new Set() };
  };
  return tree.roots.map((root) => ({ root, block: buildFrom(root.goal) }));
}
function innermostStepAt(steps: readonly Step[], at: { line: number; column: number }): StepId | undefined {
  let best: Step | undefined, bestSize = Number.MAX_SAFE_INTEGER;
  for (const s of steps) { if (!spanContainsPlace(s.span, at)) continue; const sz = spanSize(s.span); if (sz < bestSize) { best = s; bestSize = sz; } }
  return best?.id;
}
const collectEvents = (events: readonly Event[], out: Event[] = []): Event[] => { for (const ev of events) { out.push(ev); collectEvents(ev.children, out); } return out; };
type TaintEntry = { kinds: Set<DoubtKind>; keys: Set<string> };
const addTaint = (map: Map<string, TaintEntry>, name: string, kinds: Iterable<DoubtKind>, keys: Iterable<string>) => {
  const entry = map.get(name) ?? (map.set(name, { kinds: new Set(), keys: new Set() }), map.get(name)!);
  for (const k of kinds) entry.kinds.add(k); for (const key of keys) entry.keys.add(key);
};
const addAxiomTaint = (ax: string, kinds: Set<DoubtKind>, keys: Set<string>, sorryIn?: string) => {
  if (ax === "sorryAx") { kinds.add("sorry"); if (sorryIn) keys.add(doubtKey({ kind: "sorry", in: sorryIn, at: undefined })); }
  else if (!isStandardAxiom(ax)) { const kind: "native" | "axiom" = isNativeAxiom(ax) ? "native" : "axiom"; kinds.add(kind); keys.add(doubtKey({ kind, name: ax })); }
};
function buildAllTaint(facts: Facts, trust: Trust, targetDoubtKinds: ReadonlySet<DoubtKind>, targetDoubtKeys: ReadonlySet<string>) {
  const declByName = new Map<string, Decl>(facts.decls.map((d) => [d.name, d])), outsideByName = new Map<string, Outside>(facts.outside.map((o) => [o.name, o]));
  const targetUserName = declByName.get(facts.target)?.userName ?? facts.target, taint = new Map<string, TaintEntry>();
  for (const [name, doubts] of trust.below) if (doubts.length) addTaint(taint, name, doubts.map((d) => d.kind), doubts.map(doubtKey));
  for (const o of facts.outside) { const kinds = new Set<DoubtKind>(), keys = new Set<string>(); for (const ax of o.axioms) addAxiomTaint(ax, kinds, keys, o.name !== "sorryAx" ? `${o.name} (${o.home})` : undefined); if (kinds.size) addTaint(taint, o.name, kinds, keys); }
  const directDeclTaint = (d: Decl) => {
    const kinds = new Set<DoubtKind>(), keys = new Set<string>(), ownerFallback = d.visible || d.isUserDef ? d.userName : targetUserName;
    for (const s of d.sorries) { const kind: "error" | "sorry" = s.synthetic ? "error" : "sorry"; kinds.add(kind); keys.add(doubtKey({ kind, in: s.in ?? ownerFallback, at: s.at })); }
    if (d.kind === "axiom") addAxiomTaint(d.name, kinds, keys); return { kinds, keys };
  };
  for (const d of facts.decls) {
    if (d.name === facts.target) continue;
    const { kinds, keys } = directDeclTaint(d), seen = new Set([d.name]), queue = d.uses.map((ref) => ({ ref, fromHasSorries: d.sorries.length > 0 }));
    while (queue.length) {
      const { ref, fromHasSorries } = queue.shift()!; if ((ref === "sorryAx" && fromHasSorries) || seen.has(ref) || ref === facts.target) continue; seen.add(ref);
      const extTaint = outsideByName.has(ref) ? taint.get(ref) : undefined;
      if (extTaint) { for (const k of extTaint.kinds) kinds.add(k); for (const key of extTaint.keys) keys.add(key); continue; }
      const sub = declByName.get(ref);
      if (sub) { const st = directDeclTaint(sub); for (const k of st.kinds) kinds.add(k); for (const key of st.keys) keys.add(key); for (const next of sub.uses) if (!seen.has(next)) queue.push({ ref: next, fromHasSorries: sub.sorries.length > 0 }); }
    }
    if (kinds.size) addTaint(taint, d.name, kinds, keys);
  }
  if (targetDoubtKinds.size) for (const member of declByName.get(facts.target)?.group ?? []) if (member === facts.target || !declByName.has(member)) addTaint(taint, member, targetDoubtKinds, targetDoubtKeys);
  return taint;
}
function findErrorStep(goalId: GoalId, allEvents: readonly Event[], stepById: ReadonlyMap<StepId, Step>, errorMsgs: readonly Message[], fallback: boolean): string | undefined {
  let best: { text: string; size: number } | undefined;
  for (const ev of allEvents) {
    if (ev.assigned.length || !(fallback ? ev.before[0] === goalId : ev.before.includes(goalId))) continue;
    const step = stepById.get(ev.step); if (!step || (!fallback && !errorMsgs.some((m) => spanContainsPlace(step.span, m.at)))) continue;
    const sz = spanSize(step.span); if (!best || sz <= best.size) best = { text: step.text, size: sz };
  }
  return best?.text ?? (fallback ? errorMsgs[0]?.text.split(/\r?\n/)[0]?.trim() || undefined : undefined);
}
export function analyzeProofMarks({ roots, script, tree, facts, trust }: { roots: RootBlock[]; script: Script; tree: ProofTree; facts: Facts; trust: Trust }): { roots: RootBlock[]; unattributedDoubt: boolean } {
  const goalById = byId(script.goals), stepById = byId(script.steps), targetErrorMsgs = facts.messages.filter((m) => m.severity === "error" && spanContainsPlace(facts.targetSpan, m.at));
  const targetDoubts = trust.below.get(facts.target) ?? [], targetOwn = trust.own.get(facts.target) ?? [];
  const targetDoubtKinds = new Set<DoubtKind>(), targetDoubtKeys = new Set<string>(), requiredDoubts: Doubt[] = [];
  for (const d of [...targetDoubts, ...trust.paths.map((p) => p.doubt)]) { targetDoubtKinds.add(d.kind); targetDoubtKeys.add(doubtKey(d)); requiredDoubts.push(d); }
  if (targetErrorMsgs.length) targetDoubtKinds.add("error");
  const allTaint = buildAllTaint(facts, trust, targetDoubtKinds, targetDoubtKeys), allEvents = collectEvents(script.events);
  const sorrySteps = new Set<StepId>(), errorSteps = new Set<StepId>(), stepOwnDoubtKeys = new Map<StepId, Set<string>>();
  const recordKey = (sid: StepId, key: string) => (stepOwnDoubtKeys.get(sid) ?? stepOwnDoubtKeys.set(sid, new Set()).get(sid)!).add(key);
  const targetDecl = facts.decls.find((d) => d.name === facts.target);
  for (const s of targetDecl?.sorries ?? []) if (s.at) { const sid = innermostStepAt(script.steps, s.at); if (sid !== undefined) { (s.synthetic ? errorSteps : sorrySteps).add(sid); recordKey(sid, doubtKey({ kind: s.synthetic ? "error" : "sorry", in: s.in ?? targetDecl!.userName, at: s.at })); } }
  for (const d of targetOwn) if ((d.kind === "sorry" || d.kind === "error") && d.at) { const sid = innermostStepAt(script.steps, d.at); if (sid !== undefined) recordKey(sid, doubtKey(d)); }
  for (const msg of targetErrorMsgs) { const sid = innermostStepAt(script.steps, msg.at); if (sid !== undefined) errorSteps.add(sid); }
  const directCoveredKeys = new Set<string>();
  const visit = (block: Block): Block => {
    const marks = new Set(block.marks), restsOnKinds = new Set<DoubtKind>(block.restsOnKinds); let errorLabel = block.errorLabel;
    const visitedInto = block.into.map(visit), childHasError = visitedInto.some((c) => c.marks.has("error"));
    for (const sid of block.steps) {
      if (sorrySteps.has(sid)) marks.add("sorry");
      if (errorSteps.has(sid) && !childHasError) { marks.add("error"); errorLabel ??= stepById.get(sid)?.text; }
      for (const k of stepOwnDoubtKeys.get(sid) ?? []) directCoveredKeys.add(k);
    }
    const lastGoal = goalById.get(block.last);
    if (!block.into.length && lastGoal) {
      if (!tree.closes.has(block.last)) {
        const matched = findErrorStep(lastGoal.id, allEvents, stepById, targetErrorMsgs, false);
        if (matched !== undefined) { marks.add("error"); errorLabel ??= matched; }
        else if (lastGoal.closedBy === "error") { marks.add("error"); errorLabel ??= findErrorStep(lastGoal.id, allEvents, stepById, targetErrorMsgs, true); }
        else if (lastGoal.final === "open") marks.add("open"); else if (lastGoal.closedBy === "sorry") marks.add("sorry");
      } else if (lastGoal.closedBy === "sorry" || lastGoal.closedBy === "error") marks.add(lastGoal.closedBy);
    }
    const hasOwn = marks.has("sorry") || marks.has("error");
    for (const sid of block.steps) for (const name of stepById.get(sid)?.names ?? []) {
      if (name === "sorryAx" && hasOwn) continue;
      const entry = allTaint.get(name); if (entry?.kinds.size) { marks.add("restsOn"); for (const k of entry.kinds) restsOnKinds.add(k); for (const key of entry.keys) directCoveredKeys.add(key); }
    }
    return { ...block, errorLabel, marks, restsOnKinds, into: visitedInto };
  };
  const directMarked = roots.map(({ root, block }) => ({ root, block: visit(block) }));
  const targetHasDoubt = trust.paths.length > 0 || targetDoubts.length > 0, targetHasError = targetErrorMsgs.length > 0;
  const unattributedErrors = targetErrorMsgs.filter((m) => innermostStepAt(script.steps, m.at) === undefined), anyDirectMark = directMarked.some((r) => hasSubtreeMark(r.block));
  const unattributedDoubt = unattributedErrors.length > 0 || ((targetHasDoubt || targetHasError) && (!anyDirectMark || script.partial === true)) || requiredDoubts.some((d) => !directCoveredKeys.has(doubtKey(d)));
  if ((targetHasDoubt || targetHasError) && !anyDirectMark) {
    const firstError = (unattributedErrors[0] ?? targetErrorMsgs[0])?.text.split(/\r?\n/)[0]?.trim();
    return {
      unattributedDoubt,
      roots: directMarked.map(({ root, block }) => {
        const marks = new Set(block.marks), restsOnKinds = new Set<DoubtKind>(block.restsOnKinds); let errorLabel = block.errorLabel;
        if (targetHasError || targetOwn.some((d) => d.kind === "error")) { marks.add("error"); errorLabel ??= firstError; }
        else if (targetOwn.some((d) => d.kind === "sorry")) marks.add("sorry");
        else { marks.add("restsOn"); for (const d of targetDoubts) restsOnKinds.add(d.kind); if (!restsOnKinds.size) for (const p of trust.paths) restsOnKinds.add(p.doubt.kind); }
        return { root, block: { ...block, marks, restsOnKinds, errorLabel } };
      }),
    };
  }
  return { roots: directMarked, unattributedDoubt };
}
export function inlineBlocks({ roots, script }: { roots: RootBlock[]; script: Script }): RootBlock[] {
  const goalById = byId(script.goals), stepById = byId(script.steps);
  const isSpawnedOneStep = (parentStep: Step, child: Block): string | undefined => {
    if (child.into.length || child.steps.length !== 1 || child.marks.size || child.errorLabel !== undefined) return undefined;
    const goal = goalById.get(child.last); if (goal && goal.closedBy !== "proof") return undefined;
    const childStep = stepById.get(child.steps[0]); return childStep && spanStrictlyInside(parentStep.span, childStep.span) ? childStep.text : undefined;
  };
  const isInsideParent = (parentStep: Step, child: Block): boolean => { const first = child.steps.length ? stepById.get(child.steps[0]) : undefined; return first !== undefined && spanStrictlyInside(parentStep.span, first.span); };
  const transform = (raw: Block): Block => {
    const block: Block = { ...raw, steps: [...raw.steps], inlined: new Map(raw.inlined), marks: new Set(raw.marks), restsOnKinds: new Set(raw.restsOnKinds), into: raw.into.map(transform) };
    while (block.steps.length && block.into.length > 1) {
      const lastStepId = block.steps.at(-1)!, parentStep = stepById.get(lastStepId);
      if (!parentStep || !block.into.some((child) => !isInsideParent(parentStep, child))) break;
      const remaining: Block[] = [], foldedTexts = [...(block.inlined.get(lastStepId) ?? [])]; let didInline = false;
      for (const child of block.into) { const text = isSpawnedOneStep(parentStep, child); if (text !== undefined) { foldedTexts.push(text); didInline = true; } else remaining.push(child); }
      if (!didInline) break;
      block.inlined.set(lastStepId, foldedTexts);
      if (remaining.length === 1) {
        const cont = remaining[0]; block.steps.push(...cont.steps);
        for (const [k, v] of cont.inlined) block.inlined.set(k, [...(block.inlined.get(k) ?? []), ...v]);
        for (const m of cont.marks) block.marks.add(m);
        if (cont.restsOnKinds) { block.restsOnKinds ??= new Set(); for (const k of cont.restsOnKinds) block.restsOnKinds.add(k); }
        block.errorLabel = cont.errorLabel ?? block.errorLabel; block.last = cont.last; block.into = cont.into;
      } else { block.into = remaining; break; }
    }
    return block;
  };
  return roots.map(({ root, block }) => ({ root, block: transform(block) }));
}
function branchGoalSig(entryGoal: Goal | undefined, lastGoal: Goal | undefined, parentLastGoal: Goal | undefined, hyps: readonly Hyp[]): string {
  if (!entryGoal) return "";
  const added: string[] = [];
  const diff = (fromG: Goal, toG: Goal, tag: string) => {
    const fromMap = new Map<string, string>(); for (const hid of fromG.hyps) { const h = hyps[hid]; if (h) fromMap.set(h.name, hypSig(h)); }
    for (const hid of toG.hyps) { const h = hyps[hid]; if (h && !isTypeBinder(h)) { const sig = hypSig(h); if (fromMap.get(h.name) !== sig) added.push(`${tag}:${h.name}:${sig}`); } }
  };
  if (parentLastGoal) diff(parentLastGoal, entryGoal, "e"); if (lastGoal && lastGoal.id !== entryGoal.id) diff(entryGoal, lastGoal, "m");
  return `${entryGoal.target}\0${added.join("\n")}`;
}
export function foldSiblings({ roots, script }: { roots: RootBlock[]; script: Script }): RootDrawn[] {
  const goalById = byId(script.goals), stepById = byId(script.steps);
  const stepSignature = (block: Drawn) => block.steps.map((sid) => { const text = stepById.get(sid)?.text ?? `#${sid}`, inl = block.inlined.get(sid); return inl?.length ? `${text}[${inl.join(";")}]` : text; }).join("\n");
  const subtreeSignature = (block: Drawn): string => `${stepSignature(block)}|${block.errorLabel ?? ""}|(${block.into.map((c) => `${c.times}:${subtreeSignature(c)}`).join(",")})`;
  const goalSigOf = (b: Drawn, parentLast: Goal | undefined) => branchGoalSig(goalById.get(b.entry), goalById.get(b.last), parentLast, script.hyps);
  const subtreeGoalSig = (block: Drawn, parentLast: Goal | undefined): string => { const ownLast = goalById.get(block.last) ?? goalById.get(block.entry); return `${goalSigOf(block, parentLast)}|(${block.into.map((c) => subtreeGoalSig(c, ownLast)).join(",")})`; };
  const hasErrorInSubtree = (b: Drawn): boolean => b.errorLabel !== undefined || b.into.some(hasErrorInSubtree);
  const mergeChildren = (target: Drawn, extra: Drawn, targetParentLast: Goal | undefined, extraParentLast: Goal | undefined, checkGoal: boolean) => {
    if (checkGoal && (extra.differentGoals || goalSigOf(target, targetParentLast) !== goalSigOf(extra, extraParentLast))) target.differentGoals = true;
    for (const tag of extra.tags) if (!target.tags.includes(tag)) target.tags.push(tag);
    target.foldedEntries.push(...extra.foldedEntries);
    const nextT = goalById.get(target.last) ?? goalById.get(target.entry), nextE = goalById.get(extra.last) ?? goalById.get(extra.entry);
    for (let i = 0; i < target.into.length && i < extra.into.length; i++) mergeChildren(target.into[i], extra.into[i], nextT, nextE, true);
  };
  const mergeInto = (target: Drawn, extra: Drawn, differentGoals: boolean) => { target.times += extra.times; if (differentGoals || extra.differentGoals) target.differentGoals = true; mergeChildren(target, extra, undefined, undefined, false); };
  const convert = (block: Block): Drawn => {
    const parentLastGoal = goalById.get(block.last) ?? goalById.get(block.entry);
    const items = block.into.map(convert).map((drawn) => { const foldable = !hasSubtreeMark(drawn) && !hasErrorInSubtree(drawn); return { drawn, foldable, tacticSig: foldable ? subtreeSignature(drawn) : "", goalSig: foldable ? subtreeGoalSig(drawn, parentLastGoal) : "" }; });
    const exactMerged: typeof items = [], byExact = new Map<string, (typeof items)[0]>();
    for (const item of items) {
      if (!item.foldable) { exactMerged.push(item); continue; }
      const key = `${item.tacticSig}\u0001${item.goalSig}`, existing = byExact.get(key);
      if (existing) mergeInto(existing.drawn, item.drawn, false); else { byExact.set(key, item); exactMerged.push(item); }
    }
    const counts = new Map<string, number>(); for (const item of exactMerged) if (item.foldable) counts.set(item.tacticSig, (counts.get(item.tacticSig) ?? 0) + item.drawn.times);
    const merged: Drawn[] = [], byTactic = new Map<string, Drawn>();
    for (const item of exactMerged) {
      if (!item.foldable || (counts.get(item.tacticSig) ?? 0) < 3) { merged.push(item.drawn); continue; }
      const existing = byTactic.get(item.tacticSig);
      if (existing) mergeInto(existing, item.drawn, true); else { byTactic.set(item.tacticSig, item.drawn); merged.push(item.drawn); }
    }
    const tag = goalById.get(block.entry)?.tag;
    return { ...block, into: merged, times: 1, tags: tag ? [tag] : [], differentGoals: false, foldedEntries: [{ entry: block.entry, last: block.last, tag, steps: [...block.steps], inlined: new Map(block.inlined), errorLabel: block.errorLabel }], hidden: undefined };
  };
  return roots.map(({ root, block }) => ({ root, block: convert(block) }));
}
const countBlocks = (node: Drawn): number => node.into.reduce((sum, c) => sum + countBlocks(c), 1);
function summarizeSubtree(node: Drawn): { steps: number; cases: number } {
  if (node.hidden) return { ...node.hidden }; if (!node.into.length) return { steps: node.steps.length * node.times, cases: node.times };
  let steps = node.steps.length * node.times, cases = 0;
  for (const c of node.into) { const sub = summarizeSubtree(c); steps += sub.steps * node.times; cases += sub.cases * node.times; }
  return { steps, cases };
}
const cloneDrawn = (node: Drawn): Drawn => ({
  ...node, steps: [...node.steps], inlined: new Map(node.inlined), marks: new Set(node.marks),
  restsOnKinds: node.restsOnKinds ? new Set(node.restsOnKinds) : undefined, tags: [...node.tags],
  foldedEntries: node.foldedEntries.map((e) => ({ ...e, steps: [...e.steps], inlined: new Map(e.inlined) })),
  hidden: node.hidden ? { ...node.hidden } : undefined, into: node.into.map(cloneDrawn),
});
type Candidate = { parent: Drawn; index: number; size: number; depth: number };
function collectCandidates(node: Drawn, depth: number, out: Candidate[]): void {
  for (let i = 0; i < node.into.length; i++) {
    const child = node.into[i]; if (child.hidden !== undefined) continue;
    if (!hasSubtreeMark(child) && child.errorLabel === undefined) { const size = countBlocks(child); if (size > 1) out.push({ parent: node, index: i, size, depth: depth + 1 }); }
    collectCandidates(child, depth + 1, out);
  }
}
export function budgetBlocks({ roots: rawRoots, limit = PROOF_BLOCKS }: { roots: RootDrawn[]; limit?: number }): BudgetedBlocks {
  const roots = rawRoots.map(({ root, block }) => ({ root, block: cloneDrawn(block) })), totalBlocks = roots.reduce((sum, r) => sum + countBlocks(r.block), 0);
  let shownBlocks = totalBlocks;
  while (shownBlocks > limit) {
    const candidates: Candidate[] = []; for (const r of roots) collectCandidates(r.block, 0, candidates);
    if (!candidates.length) break;
    candidates.sort((a, b) => b.size - a.size || b.depth - a.depth || b.index - a.index);
    const pick = candidates[0], target = pick.parent.into[pick.index];
    pick.parent.into[pick.index] = { ...target, steps: [], inlined: new Map(), into: [], hidden: summarizeSubtree(target) };
    shownBlocks -= pick.size - 1;
  }
  return { roots, totalBlocks, shownBlocks, hiddenBlocks: Math.max(0, totalBlocks - shownBlocks) };
}
