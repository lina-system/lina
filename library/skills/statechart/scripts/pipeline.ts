import { mermaidLines, plainText, report } from "./backends.ts";
import { type Answers, type Bug, type CheckedView, type CheckResult, type Graph, PART, ruleKey, type Story, type View, type Walk } from "./ir.ts";
import { asParents, ask, bugs, drawOrder, drawRegions, labelGraph, lift, loopCheck, regionsLie, storiesOf, walk } from "./passes.ts";

function* inParts(lines: string[]) {
  for (let start = 0, size = 0, i = 0; i < lines.length; i++) {
    size += lines[i].length + 1;
    if (size > PART || i === lines.length - 1) { yield (start ? "\n" : "") + lines.slice(start, i + 1).join("\n"); start = i + 1; size = 0; }
  }
}
export function project(graph: Graph, walked: Walk, view: View, found: Bug[]) {
  const { order, rank } = drawOrder(walked);
  const draw = (answers: Answers) => { const labels = labelGraph(graph, walked, answers, rank, found); return { labels, chart: drawRegions(walked, labels, order, found, view) }; };
  const answers = ask(graph, walked, view), first = draw(answers), lie = regionsLie(first.chart.regions, first.labels, walked, order);
  const { labels, chart } = lie ? draw(asParents(walked, answers)) : first;
  loopCheck(chart, labels, walked, found);
  return { chart: lift(lie ? { ...chart, lie } : chart), stories: storiesOf(graph, found, walked, first.labels) };
}
export function compile(result: CheckResult, view: CheckedView) {
  const walked = walk(result.graph), found = [...(result.paths ?? bugs(result.graph, walked))].sort((a, b) => a.path.length - b.path.length);
  for (const p of result.properties) if (p.bug) found.push({ rule: p.rule, ...p.bug });
  const { chart, stories } = found.length || !result.paths ? project(result.graph, walked, view, found) : { chart: undefined, stories: new Map<Bug, Story>() };
  const text = report(result, found, chart, stories), files = new Map<string, Iterable<string | Uint8Array>>();
  if (chart) files.set("chart.mmd", inParts(mermaidLines(chart)));
  files.set("report.md", [text]);
  files.set("tlc.out", plainText(result.messages));
  const drawn = new Set<string>(found.filter((b) => b.rule.kind !== "property").map((b) => ruleKey(b.rule)));
  for (const { rule, outcome, messages } of [...result.rules, ...result.properties])
    if (outcome === "broken" && messages && !drawn.has(ruleKey(rule))) files.set(`tlc-${rule.name}.out`, plainText(messages));
  return { report: text, files, exit: result.exit };
}
