import { emitClassDefs, forEachCodePoint, guardMermaidKeywords, LEAN_CLASS_STYLES, mermaidTitle } from "../mermaid-common.ts";
import {
  append, BLOCK_HYPS, BLOCK_LINES, branchStatusOf, type BudgetedBlocks, type BudgetedLemmas,
  byId, byText, type CheckedLeanView, clipLine, type Doubt, type DoubtKind, type Drawn, edgeKey,
  type Facts, firstSentence, type Flow, type FlowEdge, type FlowNode, type FlowShape,
  type FoldedEntry, formatDoubt, formatStepText, type Goal, hasSubtreeMark, humanCaseTag,
  type Hyp, hypSig, isNativeAxiom, isStandardAxiom, isSyntheticNativeAx, isTypeBinder,
  type LemmaGraph, LINE_WIDTH, orderedNames, type ProofTree, restsOnLabel, type RootDrawn,
  type Script, shortName, spanContainsPlace, type Step, type StepId, stripCasePrefix,
  stripTargetPrefix, summarizeDoc, targetPrefix, type Trust, type Verdict,
} from "./ir.ts";

const SAFE = /^[A-Za-z0-9 !'()+,\-./=?[\]{}:;_⊢∀∃∈∉∧∨¬→↔←≤≥≠⟨⟩·▸×…′─\u0391-\u03A9\u03B1-\u03C9\u2080-\u208E\u2090-\u209C\u1D62-\u1D6A\u2070\u00B9\u00B2\u00B3\u2074-\u2079]$/;
const WHITE = /\p{White_Space}/u, PLACEHOLDER = /[ﬂ°¶ß]/, isControl = (c: number) => c <= 0x1f || (c >= 0x7f && c <= 0x9f);
export function encodeText(text: string): string {
  let out = "";
  forEachCodePoint(text, (code, _, ch) => { if (WHITE.test(ch)) out += " "; else if (!isControl(code)) out += !PLACEHOLDER.test(ch) && SAFE.test(ch) ? ch : `#${code};`; });
  const norm = out.replace(/ +/g, " ").trim();
  return norm ? guardMermaidKeywords(norm.replace(/\[(?=\[)/g, "#91;").replace(/\](?=\])/g, "#93;").replace(/-(?=-)/g, "#45;"), /(direction)\s+(?=LR|RL|TB|BT|TD)/gi) : "#32;";
}
export const encodeLines = (lines: readonly string[]): string => lines.map(encodeText).filter((l) => l.length > 0).join("<br/>") || "#32;";
function encodeTitle(title: string): string {
  let out = "";
  forEachCodePoint(title, (code, width, raw) => {
    const c0 = raw.charCodeAt(0); if (width === 1 && c0 >= 0xd800 && c0 <= 0xdfff) return;
    if (WHITE.test(raw)) out += " "; else if (!isControl(code) && !PLACEHOLDER.test(raw)) out += "<>&\"\\".includes(raw) ? " " : raw;
  });
  return out.replace(/ +/g, " ").trim();
}
const SHAPE_WRAP: Record<FlowShape, [string, string]> = { box: ["[", "]"], round: ["(", ")"], hexagon: ["{{", "}}"], circle: ["((", "))"], stub: ["([", "])"] };
const nodeDecl = (n: FlowNode) => { const [l, r] = SHAPE_WRAP[n.shape]; return `${n.id}${l}"${encodeLines(n.lines)}"${r}`; };
const edgeDecl = (e: FlowEdge) => { const a = e.thick ? "==>" : e.dotted ? "-.->" : "-->"; return e.label === undefined ? `${e.from} ${a} ${e.to}` : `${e.from} ${a}|"${encodeText(e.label)}"| ${e.to}`; };
export function renderFlowLines(flow: Flow): string[] {
  const safeTitle = flow.title ? encodeTitle(flow.title) : "", lines: string[] = [...mermaidTitle(safeTitle || undefined), "flowchart TD"];
  const grouped = new Set<string>(), nodeById = new Map(flow.nodes.map((n) => [n.id, n]));
  for (const [i, group] of flow.groups.entries()) {
    const members = group.nodes.filter((id) => nodeById.has(id) && !grouped.has(id)); if (!members.length) continue;
    lines.push(`  subgraph g${i} ["${encodeText(group.title)}"]`);
    for (const id of members) { grouped.add(id); lines.push(`    ${nodeDecl(nodeById.get(id)!)}`); }
    lines.push("  end");
  }
  for (const n of flow.nodes) if (!grouped.has(n.id)) lines.push(`  ${nodeDecl(n)}`);
  for (const e of flow.edges) lines.push(`  ${edgeDecl(e)}`);
  const used = new Set<string>(), assigns: string[] = [];
  for (const n of flow.nodes) for (const cls of n.classes) { used.add(cls); assigns.push(`  class ${n.id} ${cls}`); }
  if (flow.legend.length) {
    lines.push(`  subgraph lg ["Legend"]`);
    for (const [i, { text, cls }] of flow.legend.entries()) { lines.push(`    lg${i}["${encodeText(text)}"]`); used.add(cls); assigns.push(`  class lg${i} ${cls}`); }
    lines.push("  end");
  }
  emitClassDefs(lines, LEAN_CLASS_STYLES, used, assigns);
  return lines;
}
export const renderFlow = (flow: Flow): string => renderFlowLines(flow).join("\n");
const filterLegend = (items: readonly [string, string][], used: ReadonlySet<string>) => items.filter(([, cls]) => used.has(cls)).map(([text, cls]) => ({ text, cls }));
function displayNames(prefix: string, names: readonly string[], userNames: ReadonlyMap<string, string>) {
  const counts = new Map<string, number>(), stripped = new Map<string, string>(), out = new Map<string, string>();
  for (const name of names) { const s = stripTargetPrefix(prefix, userNames.get(name) ?? name); stripped.set(name, s); counts.set(s, (counts.get(s) ?? 0) + 1); }
  for (const name of names) { const s = stripped.get(name) ?? name; out.set(name, (counts.get(s) ?? 0) > 1 ? (userNames.get(name) ?? name) : s); }
  return out;
}
function doubtSummary(doubts: readonly Doubt[], ownerUserName: string): string | undefined {
  const tags: string[] = [];
  if (doubts.some((d) => d.kind === "error")) tags.push("Failing step");
  const sorryDoubts = doubts.filter((d): d is Extract<Doubt, { kind: "sorry" | "error" }> => d.kind === "sorry");
  if (sorryDoubts.length) {
    const otherOwners = [...new Set(sorryDoubts.map((d) => d.in).filter((o) => o !== ownerUserName))].sort(byText);
    tags.push(otherOwners.length && sorryDoubts.every((d) => d.in !== ownerUserName) ? clipLine(`Unproven gap (sorry in ${otherOwners.join(", ")})`, LINE_WIDTH) : "Unproven gap (sorry)");
  }
  if (doubts.some((d) => d.kind === "native")) tags.push("Unchecked native code");
  if (doubts.some((d) => d.kind === "axiom")) tags.push("Custom axiom");
  return tags.length ? tags.join(", ") : undefined;
}
export function buildLemmaChart(input: {
  budgeted: BudgetedLemmas; trust: Trust; facts: Facts; hiddenByView?: number;
  view?: CheckedLeanView; viewLabels?: ReadonlyMap<string, string>; viewGroups?: ReadonlyMap<string, string | null>;
}): Flow {
  const { budgeted: { graph, kept, hidden }, trust, facts, hiddenByView = 0, view, viewLabels, viewGroups } = input;
  const ordered = orderedNames(graph.target, kept), userNames = new Map<string, string>();
  for (const name of ordered) { const l = graph.lemmas.get(name); if (l) userNames.set(name, l.decl.userName); }
  const shortLabels = displayNames(targetPrefix(graph), ordered, userNames), doubtEdges = new Set<string>();
  for (const e of trust.paths) for (let i = 0; i + 1 < e.path.length; i++) doubtEdges.add(edgeKey({ from: e.path[i], to: e.path[i + 1] }));
  const ids = new Map<string, string>(); let nextId = 0; for (const name of ordered) ids.set(name, `n${nextId++}`);
  const nodes: FlowNode[] = [], edges: FlowEdge[] = [], usedClasses = new Set<string>(), doubtPathKinds = new Set<DoubtKind>();
  for (const name of ordered) {
    const lemma = graph.lemmas.get(name); if (!lemma) continue;
    const id = ids.get(name)!, ownDoubts = trust.own.get(name) ?? [], belowDoubts = trust.below.get(name) ?? [];
    const customLabel = viewLabels?.get(name), shortDisplay = shortLabels.get(name) ?? shortName(lemma.decl.userName), lines: string[] = [];
    if (customLabel !== undefined) lines.push(clipLine(customLabel, 120));
    else if (isSyntheticNativeAx(lemma.decl.name)) lines.push("native_decide check");
    else if (lemma.decl.doc) lines.push(summarizeDoc(lemma.decl.doc, LINE_WIDTH), clipLine(shortDisplay, LINE_WIDTH));
    else lines.push(clipLine(shortDisplay, LINE_WIDTH));
    const badge = doubtSummary(ownDoubts, lemma.decl.userName); if (badge) lines.push(badge);
    const classes: string[] = []; if (name === graph.target) classes.push("target");
    const ownKind = (["error", "sorry", "native", "axiom"] as const).find((k) => ownDoubts.some((d) => d.kind === k));
    if (ownKind) classes.push(ownKind);
    else if (belowDoubts.length && name !== graph.target) { classes.push("doubtPath"); for (const d of belowDoubts) doubtPathKinds.add(d.kind); }
    for (const cls of classes) usedClasses.add(cls);
    nodes.push({ id, lines, shape: name === graph.target ? "round" : ownDoubts.length || lemma.decl.kind === "axiom" ? "hexagon" : "box", classes });
    for (const edge of lemma.to) {
      if (!kept.has(edge.name)) continue;
      const dotted = edge.through === "definition";
      edges.push({ from: id, to: ids.get(edge.name)!, label: dotted ? "via def" : undefined, dotted, thick: doubtEdges.has(edgeKey({ from: name, to: edge.name })) });
    }
    const cutCount = hidden.get(name) ?? 0;
    if (cutCount > 0) {
      const stubId = `n${nextId++}`; usedClasses.add("stub");
      nodes.push({ id: stubId, lines: [`+${cutCount} ${cutCount === 1 ? "lemma" : "lemmas"}`], shape: "stub", classes: ["stub"] });
      edges.push({ from: id, to: stubId, label: undefined, dotted: true, thick: false });
    }
  }
  const groups: { title: string; nodes: string[] }[] = [], assignedToGroup = new Set<string>(), hasCustomGroups = !!viewGroups?.size;
  if (hasCustomGroups) {
    const byCustom = new Map<string, string[]>();
    for (const name of ordered) { const custom = viewGroups.get(name); if (custom === undefined) continue; assignedToGroup.add(name); if (custom !== null) append(byCustom, custom, ids.get(name)!); }
    for (const [title, members] of byCustom) if (members.length) groups.push({ title, nodes: members });
  }
  const mutualSeen = new Set<string>();
  for (const name of ordered) {
    if (assignedToGroup.has(name)) continue;
    const lemma = graph.lemmas.get(name); if (!lemma || lemma.decl.group.length <= 1) continue;
    const key = [...lemma.decl.group].sort(byText).join("\0"); if (mutualSeen.has(key)) continue; mutualSeen.add(key);
    const members = lemma.decl.group.filter((m) => kept.has(m) && !assignedToGroup.has(m)).map((m) => ids.get(m)!);
    if (members.length > 1) { for (const m of lemma.decl.group) if (kept.has(m)) assignedToGroup.add(m); groups.push({ title: "Mutual definitions", nodes: members }); }
  }
  if (!hasCustomGroups) {
    const byModule = new Map<string, string[]>();
    for (const name of ordered) { if (assignedToGroup.has(name)) continue; const lemma = graph.lemmas.get(name); if (lemma) append(byModule, lemma.decl.module, ids.get(name)!); }
    if (byModule.size > 1) for (const mod of [...byModule.keys()].sort(byText)) { const members = byModule.get(mod)!; if (members.length) groups.push({ title: mod, nodes: members }); }
  }
  const legend = filterLegend([
    ["Theorem", "target"], ["Unproven gap (sorry)", "sorry"], ["Failing step", "error"],
    ["Unchecked native code", "native"], ["Custom axiom", "axiom"], [restsOnLabel(doubtPathKinds), "doubtPath"], ["Hidden details", "stub"],
  ], usedClasses);
  if (edges.length) legend.push({ text: "Arrows mean uses", cls: "note" });
  if (hiddenByView > 0) legend.push({ text: `View hides ${hiddenByView} supporting ${hiddenByView === 1 ? "lemma" : "lemmas"}`, cls: "note" });
  return { title: view?.title?.lemmas ?? `${shortName(facts.target)} - lemmas`, nodes, edges, groups, legend };
}
const hypLine = (h: Hyp): string => clipLine(h.value !== undefined ? `+ ${h.name} : ${h.type} := ${h.value}` : `+ ${h.name} : ${h.type}`, LINE_WIDTH);
function newAssumptions(entryGoal: Goal, parentLastGoal: Goal | undefined, hyps: readonly Hyp[]): Hyp[] {
  if (!parentLastGoal) return [];
  const parentMap = new Map<string, string>();
  for (const hid of parentLastGoal.hyps) { const h = hyps[hid]; if (h) parentMap.set(h.name, hypSig(h)); }
  return entryGoal.hyps.map((hid) => hyps[hid]).filter((h): h is Hyp => !!h && !isTypeBinder(h) && parentMap.get(h.name) !== hypSig(h));
}
const orderHyps = (hyps: readonly Hyp[]): Hyp[] => [...hyps.filter((h) => !h.name.includes("✝")), ...hyps.filter((h) => h.name.includes("✝"))];
function tacticLines(block: Drawn, stepById: ReadonlyMap<StepId, Step>): string[] {
  const raw = block.steps.map((sid) => stepById.get(sid)).filter((s): s is Step => !!s).map((s) => clipLine(formatStepText(s, block.inlined), LINE_WIDTH));
  if (raw.length > BLOCK_LINES) raw.splice(BLOCK_LINES - 1, raw.length - (BLOCK_LINES - 1), `… +${raw.length - (BLOCK_LINES - 1)} steps`);
  if (block.errorLabel !== undefined) raw.push(clipLine(`error: ${block.errorLabel}`, LINE_WIDTH));
  return raw;
}
function invokedLemmas(block: Drawn, stepById: ReadonlyMap<StepId, Step>, graph: LemmaGraph): string[] {
  const prefix = targetPrefix(graph);
  const collect = (steps: readonly StepId[]): Set<string> => {
    const found = new Set<string>();
    for (const sid of steps) for (const name of stepById.get(sid)?.names ?? []) {
      if (name === graph.target || isSyntheticNativeAx(name)) continue;
      const lemma = graph.lemmas.get(name); if (lemma) found.add(stripTargetPrefix(prefix, lemma.decl.userName));
    }
    return found;
  };
  if (block.differentGoals && block.foldedEntries.length > 1) { const sets = block.foldedEntries.map((e) => collect(e.steps)); return [...sets[0]].filter((name) => sets.every((s) => s.has(name))).sort(byText); }
  return [...collect(block.steps)].sort(byText);
}
function trustBadgeOf(block: Drawn): string | undefined {
  if (block.marks.has("error")) return block.errorLabel ? clipLine(`Failing step: ${block.errorLabel}`, LINE_WIDTH) : "Failing step";
  if (block.marks.has("sorry")) return "Unproven gap (sorry)";
  if (block.marks.has("open")) return "Open goal";
  return block.marks.has("restsOn") ? restsOnLabel(block.restsOnKinds) : undefined;
}
export function buildProofChart({ budgeted, script, facts, graph, targetClean = true, allowProven = true, tactics = false, view }: {
  budgeted: BudgetedBlocks; script: Script; facts: Facts; graph: LemmaGraph;
  targetClean?: boolean; allowProven?: boolean; tactics?: boolean; view?: CheckedLeanView;
}): Flow {
  const goalById = byId(script.goals), stepById = byId(script.steps), isPartial = script.partial === true || budgeted.roots.some((r) => r.root.where === "term");
  const nodes: FlowNode[] = [], edges: FlowEdge[] = [], groups: { title: string; nodes: string[] }[] = [], usedClasses = new Set<string>(), usedRestsOnKinds = new Set<DoubtKind>();
  let anyDifferentGoalFold = false, nextId = 0;
  const emitBlock = (
    block: Drawn, stableId: string, parentId: string | undefined, parentLastGoal: Goal | undefined,
    ancestorRawTags: readonly string[], ancestorTainted: boolean, depth: number, isRoot: boolean,
    rootWhere: "body" | "term" | "termination", groupNodes: string[],
  ): void => {
    const id = `b${nextId++}`; groupNodes.push(id);
    const entryGoal = goalById.get(block.entry), lastGoal = goalById.get(block.last);
    const status = branchStatusOf(block.marks), isLeaf = block.into.length === 0, blockAllowProven = allowProven && !ancestorTainted;
    const rawPrimaryTag = block.tags[0], strippedPrimaryTag = rawPrimaryTag !== undefined ? stripCasePrefix({ rawTag: rawPrimaryTag, ancestorTags: ancestorRawTags }) : undefined;
    const humanPrimaryTag = strippedPrimaryTag !== undefined ? humanCaseTag(strippedPrimaryTag) : undefined;
    if (block.times > 1 && block.differentGoals) anyDifferentGoalFold = true;
    if (block.marks.has("restsOn") && block.restsOnKinds) for (const k of block.restsOnKinds) usedRestsOnKinds.add(k);
    const lines: string[] = [];
    if (block.hidden) {
      if (block.times > 1) lines.push(`×${block.times}`);
      lines.push(`${block.hidden.steps} ${block.hidden.steps === 1 ? "step" : "steps"}, ${block.hidden.cases} ${block.hidden.cases === 1 ? "case" : "cases"}${targetClean && blockAllowProven ? ", all proven" : ""}`);
      usedClasses.add("stub"); nodes.push({ id, lines, shape: "stub", classes: ["stub"] });
    } else {
      const entryAdded = entryGoal && !block.differentGoals ? orderHyps(newAssumptions(entryGoal, parentLastGoal, script.hyps)) : [];
      const entryAddedNames = new Set(entryAdded.map((h) => h.name));
      const midAdded = entryGoal && lastGoal && lastGoal.id !== entryGoal.id && !block.differentGoals ? orderHyps(newAssumptions(lastGoal, entryGoal, script.hyps).filter((h) => !entryAddedNames.has(h.name))) : [];
      const allAdded = [...entryAdded, ...midAdded], usedLemmas = invokedLemmas(block, stepById, graph);
      const branchView = view?.branch?.({
        id: stableId, goal: block.differentGoals ? "" : (entryGoal?.target ?? ""), newHyps: allAdded.map((h) => ({ ...h })),
        tactics: block.steps.map((sid) => stepById.get(sid)?.text).filter((t): t is string => t !== undefined),
        lemmas: [...usedLemmas], status, caseTag: humanPrimaryTag, rawCaseTag: rawPrimaryTag, depth, isRoot, isLeaf, times: block.times,
      });
      const badge = trustBadgeOf(block);
      if (branchView !== undefined) {
        if (block.times > 1) lines.push(`×${block.times}`);
        lines.push(clipLine(branchView.label, 120));
        if (branchView.detail !== undefined) lines.push("────────", clipLine(branchView.detail, 120));
        if (badge !== undefined) lines.push(badge);
      } else {
        if (block.times > 1) {
          const foldedTags = block.tags.map((t) => humanCaseTag(stripCasePrefix({ rawTag: t, ancestorTags: ancestorRawTags }))).join(", ");
          lines.push(clipLine(`×${block.times}${foldedTags ? ` (${foldedTags})` : ""}`, LINE_WIDTH));
        }
        const summaryLines: string[] = [];
        if (tactics) summaryLines.push(...tacticLines(block, stepById));
        else if (usedLemmas.length) summaryLines.push(clipLine(`uses ${usedLemmas.slice(0, 3).join(", ")}${usedLemmas.length > 3 ? ` (+${usedLemmas.length - 3})` : ""}`, LINE_WIDTH));
        if (badge !== undefined) summaryLines.push(badge); else if (!tactics && isLeaf && blockAllowProven) summaryLines.push("Proven");
        const goalLines: string[] = [];
        if (!block.differentGoals) {
          const shownEntry = entryAdded.slice(0, BLOCK_HYPS).map(hypLine), shownMid = midAdded.slice(0, Math.max(0, BLOCK_HYPS - shownEntry.length)).map(hypLine);
          const omittedHyps = allAdded.length - shownEntry.length - shownMid.length;
          goalLines.push(...shownEntry);
          const showTarget = entryGoal && (tactics ? !parentLastGoal || entryGoal.target !== parentLastGoal.target
            : isRoot || !parentLastGoal || entryGoal.target !== parentLastGoal.target || (!shownEntry.length && !shownMid.length && !summaryLines.length));
          if (showTarget) goalLines.push(clipLine(tactics ? `⊢ ${entryGoal.target}` : entryGoal.target, LINE_WIDTH));
          goalLines.push(...shownMid);
          if (omittedHyps > 0) goalLines.push(`+${omittedHyps} more ${omittedHyps === 1 ? "assumption" : "assumptions"}`);
        }
        lines.push(...goalLines);
        if ((tactics ? goalLines.length > 0 : goalLines.length > 0 || block.times > 1) && summaryLines.length > 0) lines.push("────────");
        lines.push(...summaryLines);
        if (!lines.length) lines.push(tactics ? "Goal" : isLeaf ? (blockAllowProven ? "Proven" : "Unverified") : "Subcase");
      }
      const classes: string[] = [];
      if (isRoot) classes.push(rootWhere === "termination" ? "termRoot" : isPartial || rootWhere === "term" ? "subRoot" : "goalRoot");
      const markCls = (["error", "sorry", "open", "restsOn"] as const).find((m) => block.marks.has(m));
      if (markCls) classes.push(markCls); else if (block.times > 1) classes.push("folded"); else if (isLeaf && !isRoot && blockAllowProven) classes.push("closed");
      for (const cls of classes) usedClasses.add(cls);
      const shape: FlowShape = block.marks.has("error") || block.marks.has("sorry") || block.marks.has("open") ? "hexagon" : isRoot || (isLeaf && !block.marks.size) ? "round" : "box";
      nodes.push({ id, lines, shape, classes });
    }
    if (parentId !== undefined) {
      let edgeLabel: string | undefined;
      if (block.tags.length) {
        const rendered = block.tags.map((rawTag) => {
          const stripped = stripCasePrefix({ rawTag, ancestorTags: ancestorRawTags });
          return view?.caseLabel?.(stripped, { id: stableId, rawTag, parentTag: ancestorRawTags.at(-1), goal: entryGoal?.target ?? "", status, isLeaf }) ?? humanCaseTag(stripped);
        });
        edgeLabel = clipLine(rendered.join(", "), view?.caseLabel !== undefined ? 64 : 36);
      }
      edges.push({ from: parentId, to: id, label: edgeLabel, dotted: false, thick: hasSubtreeMark(block) || block.errorLabel !== undefined });
    }
    const nextAncestors = rawPrimaryTag !== undefined ? [...ancestorRawTags, rawPrimaryTag] : ancestorRawTags;
    const nextTainted = ancestorTainted || block.marks.size > 0 || block.errorLabel !== undefined;
    for (const [ci, child] of block.into.entries()) emitBlock(child, `${stableId}.${ci}`, id, lastGoal ?? entryGoal, nextAncestors, nextTainted, depth + 1, false, rootWhere, groupNodes);
  };
  for (const [i, entry] of budgeted.roots.entries()) {
    const groupNodes: string[] = [];
    emitBlock(entry.block, budgeted.roots.length === 1 ? "root" : `root${i}`, undefined, undefined, [], false, 0, true, entry.root.where, groupNodes);
    if (budgeted.roots.length > 1) groups.push({ title: entry.root.where === "termination" ? "Termination proof" : entry.root.where === "term" ? `Sub-proof ${i + 1}` : `Case ${i + 1}`, nodes: groupNodes });
  }
  const legend = filterLegend([
    ["Theorem", "goalRoot"], ["Sub-proof root", "subRoot"], ["Termination goal", "termRoot"], ["Proven", "closed"],
    ["Unproven gap (sorry)", "sorry"], ["Failing step", "error"], ["Open goal", "open"], [restsOnLabel(usedRestsOnKinds), "restsOn"],
    [anyDifferentGoalFold ? "Folded branches (same steps)" : "Repeated identical branches", "folded"], ["Hidden details", "stub"],
  ], usedClasses);
  if (isPartial) legend.push({ text: "Partial proof: term-mode parts omitted", cls: "note" });
  return { title: view?.title?.proof ?? `${shortName(facts.target)} - proof`, nodes, edges, groups, legend };
}
type BlockReportEntry = { id: string; block: Drawn; entry: FoldedEntry; caseTag: string | undefined };
function collectAllEntries(block: Drawn, stableId: string, ancestorTags: readonly string[], out: BlockReportEntry[]): void {
  const entries = block.foldedEntries.length ? block.foldedEntries : [{ entry: block.entry, last: block.last, tag: block.tags[0], steps: block.steps, inlined: block.inlined, errorLabel: block.errorLabel }];
  for (const [idx, entry] of entries.entries()) out.push({ id: entries.length > 1 ? `${stableId}[${idx + 1}]` : stableId, block, entry, caseTag: entry.tag !== undefined ? humanCaseTag(stripCasePrefix({ rawTag: entry.tag, ancestorTags })) : undefined });
  const nextAncestors = block.tags[0] !== undefined ? [...ancestorTags, block.tags[0]] : ancestorTags;
  for (const [i, child] of block.into.entries()) collectAllEntries(child, `${stableId}.${i}`, nextAncestors, out);
}
export function buildReport(input: {
  facts: Facts; graph: LemmaGraph; budgetedLemmas: BudgetedLemmas; trust: Trust; verdict: Verdict;
  hiddenByView?: number; script?: Script; tree?: ProofTree; allBlocks?: RootDrawn[]; budgetedBlocks?: BudgetedBlocks;
}): string {
  const { facts, graph, budgetedLemmas, trust, verdict, hiddenByView = 0, script, tree, allBlocks, budgetedBlocks } = input;
  const lines: string[] = [`# ${facts.target}`, ""], standardAxioms = facts.axioms.filter(isStandardAxiom).sort(byText);
  const targetMessages = facts.messages.filter((m) => spanContainsPlace(facts.targetSpan, m.at));
  lines.push(verdict.clean ? `Clean. Closed proof resting on ${standardAxioms.length ? `standard axioms at most (${standardAxioms.join(", ")})` : "no axioms"}.` : `Audit findings: ${verdict.reasons.join(", ")}.`, "");
  const meta = [`File: \`${facts.file}\``, `Module: \`${facts.module}\``, `Lean: \`${facts.lean}\``];
  if (facts.package) meta.splice(2, 0, `Package: \`${facts.package}\``);
  lines.push(meta.join(" · "));
  const summary = [`Lemmas: ${budgetedLemmas.kept.size} drawn of ${budgetedLemmas.total}`];
  if (hiddenByView > 0) summary.push(`view hides ${hiddenByView} supporting ${hiddenByView === 1 ? "lemma" : "lemmas"}`);
  if (budgetedLemmas.cut > 0) summary.push(`${budgetedLemmas.cut} cut by budget`);
  if (graph.reducedEdges > 0) summary.push(`${graph.reducedEdges} transitive ${graph.reducedEdges === 1 ? "edge" : "edges"} reduced`);
  if (budgetedBlocks) { summary.push(`Proof blocks: ${budgetedBlocks.shownBlocks} drawn of ${budgetedBlocks.totalBlocks}`); if (budgetedBlocks.hiddenBlocks > 0) summary.push(`${budgetedBlocks.hiddenBlocks} summarized by budget`); }
  lines.push(`${summary.join(" · ")}.`);
  if (script !== undefined && (script.partial === true || !!budgetedBlocks?.roots.some((r) => r.root.where === "term")))
    lines.push("Note: proof.mmd covers only the tactic sub-proofs; term-mode parts of the theorem are omitted from the proof tree.");
  if (trust.paths.length) { lines.push("", "## Doubt paths"); for (const [i, entry] of trust.paths.entries()) lines.push(`${i + 1}. ${formatDoubt(entry.doubt)}: ${entry.path.map((n) => graph.lemmas.get(n)?.decl.userName ?? n).join(" -> ")}`); }
  lines.push("", "## Axioms");
  if (!facts.axioms.length) lines.push("None.");
  else for (const ax of [...facts.axioms].sort(byText)) lines.push(`- \`${ax}\` (${ax === "sorryAx" ? "unproven gap (sorry)" : isStandardAxiom(ax) ? "standard" : isNativeAxiom(ax) ? "unchecked native code" : "custom axiom"})`);
  const reportRoots = allBlocks ?? budgetedBlocks?.roots;
  if (script && reportRoots?.length) {
    const goalById = byId(script.goals), stepById = byId(script.steps), entries: BlockReportEntry[] = [];
    for (const [i, r] of reportRoots.entries()) collectAllEntries(r.block, reportRoots.length === 1 ? "root" : `root${i}`, [], entries);
    if (entries.length) {
      lines.push("", "## Goals");
      for (const item of entries) {
        const g = goalById.get(item.entry.entry); if (!g) continue;
        lines.push(`- **${item.id}${item.caseTag ? ` (${item.caseTag})` : ""}** (${branchStatusOf(item.block.marks)}, ${g.final}${g.closedBy ? `, ${g.closedBy}` : ""})`);
        for (const hid of g.hyps) { const h = script.hyps[hid]; if (h) lines.push(`  \`${h.name} : ${h.type}${h.value !== undefined ? ` := ${h.value}` : ""}\``); }
        lines.push(`  \`⊢ ${g.target}\``);
        const stepTexts = item.entry.steps.map((sid) => stepById.get(sid)).filter((s) => s !== undefined).map((s) => formatStepText(s, item.entry.inlined));
        if (stepTexts.length) lines.push(`  Tactics: ${stepTexts.map((t) => `\`${t}\``).join("; ")}`);
        if (item.entry.errorLabel !== undefined) lines.push(`  Failing step: \`${item.entry.errorLabel}\``);
      }
    }
  }
  lines.push("", "## Lemmas");
  for (const name of orderedNames(graph.target, graph.lemmas.keys())) {
    const lemma = graph.lemmas.get(name); if (!lemma) continue;
    lines.push(`- \`${lemma.decl.userName}\` (${lemma.decl.kind}, ${lemma.decl.module}${lemma.decl.line ? `:${lemma.decl.line}` : ""})${lemma.decl.doc ? ` — ${firstSentence(lemma.decl.doc)}` : ""}`);
    if (lemma.decl.statement) lines.push(`  \`${lemma.decl.statement.replace(/\s+/g, " ").trim()}\``);
    if (lemma.library.length) lines.push(`  Library: ${lemma.library.join(", ")}`);
  }
  if (tree?.notes.length) { lines.push("", "## Notes"); for (const note of tree.notes) lines.push(`- ${note}`); }
  if (targetMessages.length) { lines.push("", "## Messages"); for (const msg of targetMessages) lines.push(`- ${msg.severity} at ${msg.at.line}:${msg.at.column}: ${msg.text}`); }
  return lines.join("\n");
}
