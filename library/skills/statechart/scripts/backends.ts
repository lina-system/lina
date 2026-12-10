import {
  append, type Bug, byText, type Chart, CHART_STATES, type ChartState, type ConfigSection, EC,
  type Graph, hasSection, LEVEL, list, type Message, must, PART, type Part, type Property,
  type Region, RERUN_STATES, ruleKey, type Spec, type Stop, type Story, tupleKey, type Verdict,
} from "./ir.ts";
import { emitClassDefs, guardMermaidKeywords, mermaidTitle, TLA_MARK_STYLES } from "./mermaid-common.ts";

export const configText = (sections: ConfigSection[], extra: string[]) => [...sections.map((s) => `${s.key} ${s.tokens.join(" ")}`), ...extra].join("\n");
export const boundRun = (module: string) =>
  `---- MODULE ChartBound ----\nEXTENDS ${module}\nChartTLC == INSTANCE TLC\nChartNaturals == INSTANCE Naturals\nChartBound == ChartNaturals!<(ChartTLC!TLCGet("distinct"), ${RERUN_STATES})\n====`;
export const chartRun = ({ module, variables, invariants }: Spec, tag: string) =>
  `---- MODULE ChartRun ----\nEXTENDS ${module}\nChartTLC == INSTANCE TLC\nChartNaturals == INSTANCE Naturals\nChartBudget == ChartNaturals!<=(ChartTLC!TLCGet("distinct"), ${CHART_STATES})\nChartBroken == ${invariants.map((n) => `(IF ~${n} THEN {"${n}"} ELSE {}) \\cup `).join("")}{}\nChartMark == ChartBroken = {} \\/ ChartTLC!PrintT(<<"${tag}", <<${variables.join(", ")}>>, ChartBroken>>)\n====`;
const PREFIX: { [level: number]: string } = { [LEVEL.ERROR]: "Error: ", [LEVEL.TLCBUG]: "TLC Bug: ", [LEVEL.WARNING]: "Warning: ", [LEVEL.STATE]: "State " };
const pad = (n: number) => String(n).padStart(2, "0");
export function runtime(ms: number) {
  const t = new Date(ms > 86_400_000 ? ms - 86_400_000 : ms), [hh, mm, ss] = [t.getUTCHours(), t.getUTCMinutes(), t.getUTCSeconds()].map(pad);
  if (ms > 86_400_000) return `${Math.floor((t.getTime() - Date.UTC(t.getUTCFullYear(), 0, 1)) / 86_400_000) + 1}d ${hh}h`;
  return ms > 3_600_000 ? `${hh}h ${mm}min` : ms > 60_000 ? `${mm}min ${ss}s` : `${ss}s`;
}
const firstLine = ({ code, level }: Message, line: string) =>
  code === EC.TLC_BACK_TO_STATE ? line.replace(/^(\d+): Back to state: /, "Back to state $1: ")
    : code === EC.TLC_FINISHED ? line.replace(/^Finished in (\d+)ms/, (_, ms: string) => `Finished in ${runtime(Number(ms))}`) : (PREFIX[level] ?? "") + line;
const renderMsg = (m: Message): string => (m.beforeMarker ?? "") + firstLine(m, m.body.map((p) => (typeof p === "string" ? p : renderMsg(p))).join("\n"));
function* printed(parts: Iterable<Part>): Generator<string> {
  let warned = false, progress: Message | undefined;
  for (const part of parts) {
    if (progress?.body.length && (typeof part === "string" || part.code !== EC.TLC_STATS)) yield renderMsg(progress);
    progress = undefined;
    if (typeof part === "string") { yield part; continue; }
    if (part.code === EC.TLC_SANY_START || part.code === EC.TLC_SANY_END) continue;
    if (part.code === EC.TLC_PROGRESS_STATS) progress = part; else if (part.body.length) yield renderMsg(part);
    if (part.level === LEVEL.WARNING && !warned) { yield "(Use the -nowarning option to disable this warning.)"; warned = true; }
  }
  if (progress?.body.length) yield renderMsg(progress);
}
export function* plainText(parts: Iterable<Part>): Generator<string> {
  let chunk = "";
  for (const line of printed(parts)) { chunk += `${line}\n`; if (chunk.length >= PART) { yield chunk; chunk = ""; } }
  if (chunk) yield chunk;
}
const BLANK = /\p{White_Space}/u, SAFE = /^[\p{L}\p{N} !'()+,\-./=?[\]"_|@{}:\\^%<>]$/u;
const HAZARD = /:(?=:|$|\S*#)|\\(?=n)|%(?=%)|<(?=[\p{L}/!?])|_(?![\p{L}\p{N}])|(?<![\p{L}\p{N}])_/giu, UNDRAWN = /[\0\x80-\x9f]/;
const firstOf = new Map<number, number>();
for (const pair of ["ﬂ°", "¶ß"]) { const [first, second] = [...pair].map((c) => c.codePointAt(0) ?? 0); firstOf.set(second, first); }
const [KEPT, BLANKED, DROPPED, CODED, JOINS] = [0, 1, 2, 3, 4];
const kindOf = (n: number) => { const c = String.fromCodePoint(n); return (c === " " ? KEPT : BLANK.test(c) ? BLANKED : UNDRAWN.test(c) ? DROPPED : SAFE.test(c) ? KEPT : CODED) | (firstOf.has(n) ? JOINS : 0); };
const ASCII = Uint8Array.from({ length: 128 }, (_, n) => kindOf(n)), wide = new Map<number, number>();
const kindAt = (n: number) => (n < 128 ? ASCII[n] : (wide.get(n) ?? (wide.set(n, kindOf(n)), wide.get(n)!)));
const encode = (s: string, ref: (n: number) => string) => {
  let out = "", run = 0, last = -1;
  for (let i = 0; i < s.length;) {
    let n = s.charCodeAt(i), width = 1;
    if (n >= 0xd800 && n <= 0xdfff) { const low = s.charCodeAt(i + 1); if (n <= 0xdbff && low >= 0xdc00 && low <= 0xdfff) { n = 0x10000 + ((n - 0xd800) << 10) + (low - 0xdc00); width = 2; } else n = 0xfffd; }
    let kind = kindAt(n);
    if (kind === DROPPED) { out += s.slice(run, i); run = i + width; }
    else {
      const joined = kind >= JOINS && firstOf.get(n) === last; kind &= ~JOINS;
      if (joined || kind !== KEPT) { out += s.slice(run, i); if (joined) out += ref(0x2060); if (kind === KEPT) run = i; else { out += kind === BLANKED ? " " : ref(n); run = i + width; } }
      last = n;
    }
    i += width;
  }
  return out + s.slice(run);
};
const code = (s: string, ref: (n: number) => string) => encode(s, ref).replace(/(?<=marker-end=)"/g, `${ref(0x2060)}"`).replace(HAZARD, (c) => ref(c.charCodeAt(0)));
const esc = (s: string, quoted = false) => {
  const plain = code(s, (n) => `#${n};`), out = quoted ? plain.replaceAll('"', "#34;") : plain;
  if (!out.trim()) return "#32;";
  const turned = guardMermaidKeywords(out, /(direction)\s+(?=LR|RL|TB|BT)/gi);
  return turned.includes("[[") ? turned.replace(/\[(?=\[)/g, "#91;") : turned;
};
const or = (names: Iterable<string>) => [...names].sort(byText).join(" or ");
type Edge = { from: string[]; start: boolean; to: string[]; label: string | undefined };
const within = (parent: string[], path: string[]) => path.length >= parent.length && parent.every((p, i) => path[i] === p);
const wayIn = (e: Edge) => tupleKey([e.start, e.from]);
export function drawnEdges(r: Region): Edge[] {
  let out: Edge[] = [
    ...r.states.filter((s) => s.start).map((s) => ({ from: [] as string[], start: true, to: s.path, label: undefined })),
    ...r.steps.map((s) => ({ from: s.from, start: false, to: s.to, label: s.label + (s.when ? ` [${s.when}]` : "") })),
  ];
  const parents = new Map<string, string[]>();
  for (const s of r.states) for (let i = 1; i < s.path.length; i++) { const p = s.path.slice(0, i); parents.set(tupleKey(p), p); }
  for (const parent of [...parents.values()].sort((a, b) => a.length - b.length)) {
    const into = out.filter((e) => e.to.length > parent.length && within(parent, e.to) && !within(parent, e.from));
    if (!into.length || into.some((e) => wayIn(e) !== wayIn(into[0]))) continue;
    const one = into.length === 1, at = out.indexOf(into[0]); out = out.filter((e) => !into.includes(e));
    out.splice(at, 0, { ...into[0], to: parent, label: one ? into[0].label : undefined }, ...into.map((e) => ({ from: parent, start: true, to: e.to, label: one ? undefined : e.label })));
  }
  return out;
}
export function mermaidLines(chart: Chart) {
  let next = 0; const marks: string[] = [], used = new Set<string>(), rules = { breaks: new Set<string>(), mayBreak: new Set<string>() };
  const region = (r: Region) => {
    const out: string[] = [], topIds = new Map<string, string>(), nestedIds = new Map<string, string>(), known = new Map<string[], string>();
    const id = (path: string[]) => { const top = path.length === 1, named = top ? topIds : nestedIds, k = top ? path[0] : tupleKey(path); return named.get(k) ?? (named.set(k, `s${next++}`), named.get(k)!); };
    const idOf = (path: string[]) => known.get(path) ?? (known.set(path, id(path)), known.get(path)!);
    const drawn = drawnEdges(r), line = (e: Edge, indent: string) => `${indent}${e.start ? "[*]" : idOf(e.from)} --> ${idOf(e.to)}${e.label === undefined ? "" : `: ${esc(e.label)}`}`;
    const tree = (prefix: string[], indent: string, below: ChartState[]) => {
      const heads = new Map<string, ChartState[]>(); for (const s of below) append(heads, s.path[prefix.length], s);
      for (const [head, under] of heads) {
        const path = [...prefix, head], inner: ChartState[] = []; let leaf: ChartState | undefined;
        for (const s of under) if (s.path.length > path.length) inner.push(s); else leaf = s;
        if (inner.length) {
          out.push(`${indent}state "${esc(head, true)}" as ${id(path)} {`); tree(path, indent + "  ", inner);
          const k = tupleKey(path); for (const e of drawn) if (e.start && tupleKey(e.from) === k) out.push(line(e, `${indent}  `));
          out.push(`${indent}}`);
        } else if (leaf) {
          const sid = idOf(leaf.path); out.push(`${indent}${sid}: ${esc(head)}`);
          let mark: "breaks" | "mayBreak" | undefined = leaf.breaks.length && !leaf.works ? "mayBreak" : undefined;
          if (mark) { for (const b of leaf.breaks) if (b.always) mark = "breaks"; for (const b of leaf.breaks) rules[mark].add(b.rule.name); }
          const color = leaf.group === undefined ? undefined : chart.colors[String(leaf.group)];
          for (const cls of [color, mark, leaf.lead && "bugPath", leaf.repeats && "repeats"]) if (cls) { used.add(cls); marks.push(`  class ${sid} ${cls}`); }
        }
      }
    };
    tree([], "  ", r.states); for (const e of drawn) if (!e.start || !e.from.length) out.push(line(e, "  ")); return out;
  };
  let body: string[];
  if (chart.regions.length > 1) {
    body = [`  state "At the same time" as all {`];
    for (const [i, r] of chart.regions.entries()) { if (i) body.push("    --"); body.push(`    state "${esc(r.name, true)}" as r${i} {`, ...region(r).map((l) => `    ${l}`), "    }"); }
    body.push("  }");
  } else body = region(chart.regions[0]);
  const legend = [
    ...Object.entries(chart.colors), [`Breaks ${or(rules.breaks)}`, "breaks"], [`Breaks ${or(rules.mayBreak)} in some cases`, "mayBreak"],
    [`Path to the ${or(chart.paths)} bug`, "bugPath"], [`Repeats forever, so ${or(chart.loops)} breaks`, "repeats"],
  ].filter(([, cls]) => used.has(cls));
  const title = chart.title && code(chart.title, (n) => `ﬂ°°${n}¶ß`).replaceAll("<", "ﬂ°°60¶ß");
  const lines: string[] = [...mermaidTitle(title), "stateDiagram-v2"];
  if (chart.regions.length > 1) lines.push("  direction LR");
  if (legend.length) { lines.push(`  state "Legend" as legend {`, ...legend.map(([t], i) => `    lg${i}: ${esc(t)}`), "  }"); for (const [i, [, cls]] of legend.entries()) lines.push(`  class lg${i} ${cls}`); }
  lines.push(...body); emitClassDefs(lines, TLA_MARK_STYLES, used, marks); return lines;
}
export const mermaid = (chart: Chart) => mermaidLines(chart).join("\n");
const stepsOf = (story: Story) => story.map(({ step, state }) => ({ step, state: Object.entries(state).map(([name, names]) => (name ? `${name} ` : "") + names.join(" / ")).join(", ") }));
const forever = (loop: { state: string }[], stutters: boolean | undefined) => {
  const runs = [...new Set(loop.map((p) => `"${p.state}"`))];
  return stutters ? `The run stops in ${runs[0]} forever.` : runs.length === 1 ? `The run stays in ${runs[0]} forever.` : `The run loops through ${list(runs)} forever.`;
};
export function report(
  { spec, graph, paths, rules, properties, stop, drawing, states }: {
    spec: Spec; graph: Graph; paths: Bug[] | undefined; rules: Verdict[]; properties: Property[];
    stop: Stop | undefined; drawing: { status: number | null } | undefined; states: { distinct: number; initial: number; complete: boolean; cut: boolean };
  },
  found: Bug[], chart: Chart | undefined, stories: Map<Bug, Story>,
) {
  let size = 0, arrows = 0, past = 0, pastSteps = 0, excluded = 0;
  for (const r of chart?.regions ?? []) { size += r.states.length; arrows += r.steps.length; }
  for (const s of graph.states.values()) if (s.excluded) excluded++; else if (s.past) past++;
  for (const t of graph.steps) if (must(graph.states, t.to).past) pastSteps++;
  const includes = (n: number) => (chart ? `, and the chart includes ${n === 1 ? "it" : "them"}` : "");
  const out = [
    `# ${spec.module}`, "",
    paths
      ? `TLC reached ${states.complete && !states.cut && states.distinct > CHART_STATES ? `${states.distinct.toLocaleString("en-US")} states, more than` : "more states than"} the chart budget of ${CHART_STATES}, so ${chart ? `the chart draws only the bug paths: ${size} states and ${arrows} arrows` : "the command wrote no chart.mmd"}.`
      : `TLC reached ${graph.states.size - past - excluded} states and ${graph.steps.length - pastSteps} steps. The chart draws ${size} states and ${arrows} arrows.`,
  ];
  if (drawing) out.push(`TLC stopped the drawing run with exit ${drawing.status}, so the chart draws only the states that it reached before it stopped.`);
  if (!paths && !drawing && graph.states.size === past + excluded)
    out.push(states.initial ? "Every initial state is outside the constraints, so TLC explores none of them." : "TLC found no state that satisfies Init, so no state can break a rule.");
  if (past) out.push(`${past === 1 ? "1 state outside the constraints ends" : `${past} states outside the constraints each end`} a rule's path${includes(past)}. TLC checks the rules in a state outside the constraints, but it does not explore past it.`);
  if (excluded) out.push(`${excluded === 1 ? "1 step that the constraints exclude ends" : `${excluded} steps that the constraints exclude each end`} a rule's path${includes(excluded)}. TLC checks the rules after such a step, but it does not take the step.`);
  if (chart?.inside) out.push(`The chart does not draw ${chart.inside} steps that stay in one chart state.`);
  if (chart?.quiet) out.push(`The view hides ${chart.quiet} steps, so the chart does not draw them.`);
  for (const { rule, outcome } of rules)
    if (!paths && rule.kind === "deadlock" && outcome === "broken" && (drawing || hasSection(spec, "CONSTRAINT", "ACTION_CONSTRAINT")))
      out.push(drawing ? "The chart marks only the deadlock that TLC reports, because the drawing run stopped before it reached every state."
        : "The chart marks only the deadlock that TLC reports. Under a CONSTRAINT or an ACTION_CONSTRAINT, a state with no step in the chart can still have steps that the constraints leave out, and TLC does not count it as a deadlock.");
  if (chart?.lie) out.push(`${chart.lie} So the chart draws parent states in place of regions.`);
  out.push(...(chart?.notes ?? []));
  const merged = ["VIEW", "SYMMETRY"].filter((k) => hasSection(spec, k));
  if (chart && merged.length) out.push(`With ${list(merged)}, TLC keeps one representative for each group of states that it counts as the same. An arrow can lead to the representative rather than to the state that the step reaches.`);
  for (const bug of found) {
    const steps = `${bug.path.length} step${bug.path.length === 1 ? "" : "s"}`;
    out.push("", `## ${bug.rule.name} breaks`, bug.rule.kind === "property" ? `TLC's counterexample is in tlc-${bug.rule.name}.out. It has ${steps}:` : `The shortest path has ${steps}:`);
    const path = stepsOf(must(stories, bug)); for (const [i, p] of path.entries()) out.push(`${i}. ${p.step ? `${p.step}: ` : ""}${p.state}`);
    if (bug.loop !== undefined) out.push(forever(path.slice(bug.loop), bug.stutters));
  }
  const drawn = new Set(found.map((b) => ruleKey(b.rule))), holds: string[] = [], unchecked: string[] = [];
  for (const { rule, outcome, messages } of [...rules, ...properties]) {
    if (outcome === "holds") holds.push(rule.name);
    else if (outcome === "not checked") unchecked.push(rule.name);
    else if (messages && !drawn.has(ruleKey(rule))) out.push("", `## ${rule.name} breaks`, `TLC found a counterexample. It is in tlc-${rule.name}.out.`);
  }
  if (holds.length) out.push("", "## Rules that hold", holds.join(", "));
  if (unchecked.length) out.push("", "## Rules not checked", unchecked.join(", "));
  if (unchecked.length && states.cut) out.push(`After the first break, each TLC run stops at ${RERUN_STATES.toLocaleString("en-US")} distinct states. A run reached that bound before it checked ${unchecked.length === 1 ? "this rule" : "these rules"} in every state.`);
  if (stop) out.push(...(unchecked.length ? [`TLC stopped with exit ${stop.status} before it checked ${unchecked.length === 1 ? "this rule" : "these rules"}:`] : ["", "## TLC stopped", `TLC stopped with exit ${stop.status}:`]), `\`\`\`\n${stop.message}\n\`\`\``);
  for (const p of properties) if (p.outcome === "holds" && p.initialOnly) out.push(`TLC checked ${p.rule.name} only in the initial states, because it has no [], <>, or ~>. List it as an INVARIANT to check every state.`);
  return out.join("\n");
}
