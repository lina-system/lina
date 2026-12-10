export const FORMAT_VERSION = 1 as const, SUPPORTED_LEAN = "v4.34.1" as const, LEMMA_NODES = 60, PROOF_BLOCKS = 40, BLOCK_LINES = 8, BLOCK_HYPS = 3, LINE_WIDTH = 64;
export type GoalId = number; export type StepId = number;
export type Place = { line: number; column: number }; export type Span = { line: number; column: number; endLine: number; endColumn: number };
export type DeclKind = "theorem" | "axiom" | "def" | "opaque" | "inductive" | "constructor" | "recursor" | "quot";
export const DECL_KINDS: readonly DeclKind[] = ["theorem", "axiom", "def", "opaque", "inductive", "constructor", "recursor", "quot"];
export type SorryUse = { synthetic: boolean; at: Place | undefined; in?: string };
export type Decl = { name: string; userName: string; kind: DeclKind; visible: boolean; isUserDef: boolean; module: string; line: number | undefined; doc: string | undefined; statement: string; group: string[]; uses: string[]; sorries: SorryUse[] };
export type Outside = { name: string; kind: DeclKind; home: string; axioms: string[] };
export type Hyp = { name: string; type: string; value: string | undefined };
export type GoalFinal = "assigned" | "open" | "gone"; export type GoalClosedBy = "proof" | "sorry" | "error" | undefined;
export type Goal = { id: GoalId; tag: string | undefined; hyps: number[]; target: string; final: GoalFinal; closedBy: GoalClosedBy };
export type Step = { id: StepId; kind: string; text: string; span: Span; names: string[] };
export type Event = { step: StepId; before: GoalId[]; after: GoalId[]; assigned: GoalId[]; declared: GoalId[]; reach: [GoalId, GoalId[]][]; children: Event[] };
export type Root = { goal: GoalId; where: "body" | "term" | "termination" };
export type Script = { bodyText: string; roots: Root[]; goals: Goal[]; hyps: Hyp[]; steps: Step[]; events: Event[]; partial?: boolean };
export type Message = { severity: "error" | "warning"; at: Place; text: string };
export type Facts = { format: 1; lean: string; file: string; module: string; package: string | undefined; target: string; targetSpan: Span; axioms: string[]; decls: Decl[]; outside: Outside[]; script: Script | undefined; messages: Message[] };
export type Through = "proof" | "definition"; export type LemmaSorry = { in: string; synthetic: boolean; at: Place | undefined };
export type Lemma = { decl: Decl; to: { name: string; through: Through }[]; library: string[]; axioms: string[]; sorries: LemmaSorry[] };
export type LemmaGraph = { target: string; lemmas: Map<string, Lemma>; reducedEdges: number };
export type DoubtKind = "sorry" | "error" | "axiom" | "native";
export type Doubt = { kind: "sorry" | "error"; in: string; at: Place | undefined } | { kind: "axiom" | "native"; name: string };
export type Trust = { own: Map<string, Doubt[]>; below: Map<string, Doubt[]>; paths: { doubt: Doubt; path: string[] }[] };
export type TrustStatus = "clean" | "sorry" | "error" | "axiom" | "native" | "restsOn";
export type BranchStatus = "clean" | "sorry" | "error" | "open" | "restsOn";
export type BudgetedLemmas = { graph: LemmaGraph; kept: Set<string>; hidden: Map<string, number>; total: number; cut: number };
export type Close = { step: StepId; opens: GoalId[] }; export type ProofTree = { roots: Root[]; closes: Map<GoalId, Close>; notes: string[] };
export type Mark = "sorry" | "error" | "open" | "restsOn";
export type Block = { entry: GoalId; steps: StepId[]; inlined: Map<StepId, string[]>; errorLabel: string | undefined; last: GoalId; into: Block[]; marks: Set<Mark>; restsOnKinds?: Set<DoubtKind> };
export type RootBlock = { root: Root; block: Block };
export type FoldedEntry = { entry: GoalId; last: GoalId; tag: string | undefined; steps: StepId[]; inlined: Map<StepId, string[]>; errorLabel: string | undefined };
export type Drawn = Omit<Block, "into"> & { into: Drawn[]; times: number; tags: string[]; differentGoals: boolean; foldedEntries: FoldedEntry[]; hidden: { steps: number; cases: number } | undefined };
export type RootDrawn = { root: Root; block: Drawn };
export type BudgetedBlocks = { roots: RootDrawn[]; totalBlocks: number; shownBlocks: number; hiddenBlocks: number };
export type Verdict = { clean: boolean; reasons: string[] };
export type LemmaViewInfo = { name: string; userName: string; shortName: string; kind: DeclKind; module: string; line: number | undefined; doc: string | undefined; statement: string; isTarget: boolean; status: TrustStatus; axioms: string[]; library: string[] };
export type LemmaViewAnswer = { hide: true } | { hide: false; label: string; group: string | undefined };
export type BranchViewInfo = { id: string; goal: string; newHyps: Hyp[]; tactics: string[]; lemmas: string[]; status: BranchStatus; caseTag: string | undefined; rawCaseTag: string | undefined; depth: number; isRoot: boolean; isLeaf: boolean; times: number };
export type BranchViewAnswer = { label: string; detail: string | undefined };
export type CaseLabelInfo = { id: string; rawTag: string; parentTag: string | undefined; goal: string; status: BranchStatus; isLeaf: boolean };
export type LeanViewTitle = { lemmas: string | undefined; proof: string | undefined };
export const leanViewChecked: unique symbol = Symbol("leanViewChecked");
export type CheckedLeanView = {
  readonly [leanViewChecked]: true; readonly title: LeanViewTitle | undefined;
  readonly lemma: ((info: LemmaViewInfo) => LemmaViewAnswer | undefined) | undefined;
  readonly group: ((info: LemmaViewInfo) => string | null | undefined) | undefined;
  readonly branch: ((info: BranchViewInfo) => BranchViewAnswer | undefined) | undefined;
  readonly caseLabel: ((tag: string, info: CaseLabelInfo) => string | undefined) | undefined;
};
export type LemmaViewApplied = { graph: LemmaGraph; labels: Map<string, string>; groups: Map<string, string | null>; hiddenCount: number };
export type LeanCompileOptions = { view?: CheckedLeanView; tactics?: boolean };
export type FlowShape = "box" | "round" | "hexagon" | "circle" | "stub";
export type FlowNode = { id: string; lines: string[]; shape: FlowShape; classes: string[] };
export type FlowEdge = { from: string; to: string; label: string | undefined; dotted: boolean; thick: boolean };
export type Flow = { title: string | undefined; nodes: FlowNode[]; edges: FlowEdge[]; groups: { title: string; nodes: string[] }[]; legend: { text: string; cls: string }[] };
export type CompileOutput = { report: string; files: Map<string, string>; exit: 0 | 1 };
const STANDARD_SET: ReadonlySet<string> = new Set(["propext", "Classical.choice", "Quot.sound"]);
const COMPILER_SET: ReadonlySet<string> = new Set(["Lean.ofReduceBool", "Lean.ofReduceNat", "Lean.trustCompiler"]);
const NATIVE_AXIOM_RE = /(?:^|\.)_native\.[^.]+\.ax(?:_\d+)?$/;
const STANDARD_CASE_TAGS: Readonly<Record<string, string>> = {
  mp: "Forward", mpr: "Reverse", inl: "Left case", inr: "Right case", zero: "Base case",
  succ: "Inductive step", nil: "Empty list", cons: "Non-empty list", true: "When true", false: "When false",
};
export const byText = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);
export const list = (items: readonly string[], join = "and"): string =>
  items.length <= 2 ? items.join(` ${join} `) : `${items.slice(0, -1).join(", ")}, ${join} ${items[items.length - 1]}`;
export const isStandardAxiom = (name: string): boolean => STANDARD_SET.has(name);
export const isNativeAxiom = (name: string): boolean => COMPILER_SET.has(name) || NATIVE_AXIOM_RE.test(name);
export const isSyntheticNativeAx = (name: string): boolean => NATIVE_AXIOM_RE.test(name);
export const sortUnique = (items: Iterable<string>): string[] => [...new Set(items)].sort(byText);
export const append = <K, V>(map: Map<K, V[]>, key: K, value: V): void => { const v = map.get(key); if (v) v.push(value); else map.set(key, [value]); };
export const byId = <T extends { id: number }>(items: readonly T[]): Map<number, T> => new Map(items.map((item) => [item.id, item]));
export const orderedNames = (target: string, names: Iterable<string>): string[] => [target, ...[...names].filter((n) => n !== target).sort(byText)];
export const targetPrefix = (graph: LemmaGraph): string => {
  const u = graph.lemmas.get(graph.target)?.decl.userName ?? graph.target, dot = u.indexOf(".");
  return dot === -1 ? "" : u.slice(0, dot + 1);
};
export const stripTargetPrefix = (prefix: string, name: string): string => (prefix && name.startsWith(prefix) ? name.slice(prefix.length) : name);
export const mergeEdge = (to: Map<string, Through>, name: string, through: Through): void => { const prev = to.get(name); if (prev === undefined || through === "proof") to.set(name, through); };
export const sortedEdges = (to: Map<string, Through>): { name: string; through: Through }[] =>
  [...to.entries()].sort(([a], [b]) => byText(a, b)).map(([name, through]) => ({ name, through }));
export const edgeKey = (edge: { from: string; to: string }): string => `${edge.from}\0${edge.to}`;
export const shortName = (name: string): string => name.split(".").at(-1) ?? name;
export const firstSentence = (doc: string): string => { const clean = doc.replace(/\s+/g, " ").trim(); return clean.match(/^(.+?[.!?])(?:\s|$)/)?.[1] ?? clean; };
export const clipLine = (text: string, width: number = LINE_WIDTH): string => {
  const clean = text.replace(/\s+/g, " ").trim(), points = Array.from(clean);
  if (points.length <= width) return clean;
  const max = Math.max(1, width - 1), cut = points[max] === " " ? max : points.slice(0, max).lastIndexOf(" ");
  return cut > 0 ? `${points.slice(0, cut).join("").replace(/[,:;([-]+$/, "").trimEnd()}…` : `${points.slice(0, max).join("")}…`;
};
export const summarizeDoc = (doc: string, width: number = LINE_WIDTH): string => {
  const clean = firstSentence(doc).replaceAll("`", "").replace(/\s+/g, " ").trim();
  if (Array.from(clean).length <= width) return clean;
  const colonAt = clean.indexOf(": "), prefix = colonAt >= 0 ? clean.slice(0, colonAt).trimEnd() : "", len = Array.from(prefix).length;
  return len >= 12 && len <= width ? prefix : clipLine(clean, width);
};
export const stripCasePrefix = ({ rawTag, ancestorTags }: { rawTag: string; ancestorTags: readonly string[] }): string => {
  let best = rawTag, longest = -1;
  for (const anc of ancestorTags) if (anc) { const pfx = `${anc}.`; if (rawTag.startsWith(pfx) && pfx.length > longest) { longest = pfx.length; best = rawTag.slice(pfx.length); } }
  return best;
};
export const humanCaseTag = (tag: string): string => tag.split(".").map((s) => STANDARD_CASE_TAGS[s] ?? s).join(" / ");
const placeLeq = (a: Place, b: Place): boolean => a.line < b.line || (a.line === b.line && a.column <= b.column);
export const spanContainsPlace = (span: Span, at: Place): boolean =>
  placeLeq({ line: span.line, column: span.column }, at) && placeLeq(at, { line: span.endLine, column: span.endColumn });
export const spanStrictlyInside = (outer: Span, inner: Span): boolean =>
  placeLeq({ line: outer.line, column: outer.column }, { line: inner.line, column: inner.column }) &&
  placeLeq({ line: inner.endLine, column: inner.endColumn }, { line: outer.endLine, column: outer.endColumn }) &&
  (outer.line !== inner.line || outer.column !== inner.column || outer.endLine !== inner.endLine || outer.endColumn !== inner.endColumn);
export const spanSize = (span: Span): number => (span.endLine - span.line) * 10000 + (span.endColumn - span.column);
export const hypSig = (h: Hyp): string => (h.value !== undefined ? `${h.type} := ${h.value}` : h.type);
export const isTypeBinder = (h: Hyp): boolean => /^(?:Type|Sort)(?: |$)/.test(h.type);
export const formatStepText = (step: Step, inlined: ReadonlyMap<StepId, string[]>): string => {
  const inl = inlined.get(step.id)?.filter((t) => !step.text.includes(t));
  return inl?.length ? `${step.text} [${inl.join("; ")}]` : step.text;
};
export const hasSubtreeMark = <T extends { marks: ReadonlySet<Mark>; into: readonly T[] }>(block: T, mark?: Mark): boolean =>
  (mark ? block.marks.has(mark) : block.marks.size > 0) || block.into.some((c) => hasSubtreeMark(c, mark));
export const trustStatusOf = ({ own, below }: { own: readonly Doubt[]; below: readonly Doubt[] }): TrustStatus =>
  (["error", "sorry", "native", "axiom"] as const).find((k) => own.some((d) => d.kind === k)) ?? (below.length > 0 ? "restsOn" : "clean");
export const branchStatusOf = (marks: ReadonlySet<Mark>): BranchStatus =>
  (["error", "sorry", "open", "restsOn"] as const).find((m) => marks.has(m)) ?? "clean";
export const restsOnLabel = (kinds: ReadonlySet<DoubtKind> | undefined): string => {
  if (!kinds?.size) return "Depends on unproven gap";
  const parts = ([["sorry", "unproven gap"], ["error", "failing step"], ["axiom", "custom axiom"], ["native", "native_decide"]] as [DoubtKind, string][])
    .filter(([k]) => kinds.has(k)).map(([, label]) => label);
  return parts.length > 0 ? `Depends on ${parts.join(" / ")}` : "Depends on unproven gap";
};
export const doubtKey = (d: Doubt): string =>
  "name" in d ? `${d.kind}\0${d.name}` : `${d.kind}\0${d.in}\0${d.at ? `${d.at.line}:${d.at.column}` : ""}`;
export const formatDoubt = (d: Doubt): string =>
  "name" in d
    ? (d.kind === "native" ? `unchecked native code (${d.name})` : `custom axiom ${d.name}`)
    : `${d.kind === "sorry" ? "unproven gap (sorry)" : "failing step"} in ${d.in}${d.at ? ` (${d.at.line}:${d.at.column})` : ""}`;
