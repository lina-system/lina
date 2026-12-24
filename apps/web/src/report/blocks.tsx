import type { ComponentChildren, VNode } from "preact";
import { cellNumber, tableOf, type DocRules } from "../markdown";
import { Chart, MAX_SERIES, type ChartData, type ChartKind } from "../ui/chart";
import { WarnIcon } from "../ui/icons";
import { REPORT_WORD, SEP } from "../../../client/src/words";
import { BrokenBlock } from "./broken";
import { MermaidBlock } from "./mermaid";

export type CalloutKind = "note" | "decision" | "warning";
export type Block =
  | { readonly kind: "chart"; readonly data: ChartData }
  | { readonly kind: "mermaid"; readonly source: string }
  | { readonly kind: "callout"; readonly tone: CalloutKind; readonly title: string | null; readonly body: readonly string[] }
  | { readonly kind: "fold"; readonly title: string; readonly body: readonly string[]; readonly holds: CalloutKind | null }
  | { readonly kind: "broken"; readonly name: string; readonly error: string };

const CHART_KINDS: Readonly<Record<string, ChartKind | "share">> = { bar: "bar", line: "line", share: "share", ratio: "share", donut: "donut", pie: "donut", stacked: "stacked" };
const CALLOUTS: readonly CalloutKind[] = ["note", "decision", "warning"];
const broken = (name: string, error: string): Block => ({ kind: "broken", name, error });

export function parseBlock(info: string, body: readonly string[]): Block | null {
  const [name = "", ...rest] = info.split(/\s+/).filter(Boolean), args = rest.join(" ");
  if (name === "mermaid" || name === "lina:mermaid") {
    const source = body.join("\n");
    return source.trim() ? { kind: "mermaid", source } : broken(REPORT_WORD.diagram, REPORT_WORD.emptyBlock);
  }
  if (!name.startsWith("lina:")) return null;
  if (name === "lina:chart") return parseChart(args, body);
  if (name === "lina:callout") return parseCallout(args, body);
  if (name === "lina:fold") return args.trim() ? { kind: "fold", title: args.trim(), body, holds: foldHolds(body) } : broken(REPORT_WORD.fold, REPORT_WORD.noTitle);
  return broken(REPORT_WORD.report, REPORT_WORD.unknownBlock(name));
}

export function parseChart(args: string, body: readonly string[]): Block {
  const fail = (error: string) => broken(REPORT_WORD.chart, error);
  let [kindWord = "", ...titleWords] = args.split(/\s+/).filter(Boolean);
  if (kindWord && !Object.hasOwn(CHART_KINDS, kindWord.toLowerCase())) { titleWords = [kindWord, ...titleWords]; kindWord = ""; }
  let title = titleWords.length ? titleWords.join(" ") : null;
  for (const line of body) {
    const pair = /^\s*(type|title)\s*:\s*(.+?)\s*$/i.exec(line);
    if (pair) { if (pair[1].toLowerCase() === "type") kindWord = pair[2]; else title = pair[2]; }
  }
  const kind = kindWord ? CHART_KINDS[kindWord.toLowerCase()] : "bar";
  if (!kind) return fail(REPORT_WORD.chartKind(kindWord));
  const table = tableOf(body);
  if (!table) return fail(REPORT_WORD.noTable);
  const rows = table.rows.filter((r) => r.some((c) => c.trim())), names = table.head.slice(1);
  if (!rows.length || !names.length) return fail(REPORT_WORD.noRows);
  if (names.length > MAX_SERIES) return fail(REPORT_WORD.tooManySeries(names.length));
  const series = [];
  for (let c = 0; c < names.length; c += 1) {
    const values: number[] = [];
    for (const row of rows) {
      const cell = row[c + 1] ?? "", value = cellNumber(cell);
      if (value === null) return fail(REPORT_WORD.notNumber(cell));
      values.push(value);
    }
    series.push({ name: names[c], values });
  }
  const drawn: ChartKind = kind === "share" ? (series.length === 1 ? "donut" : "stacked") : kind;
  if (drawn === "donut" && series.length > 1) return fail(REPORT_WORD.tooManySeries(series.length));
  if (drawn === "donut" || drawn === "stacked") {
    for (const [c, each] of series.entries()) {
      const at = each.values.findIndex((v) => v < 0);
      if (at >= 0) return fail(REPORT_WORD.negativeShare(rows[at][c + 1] ?? ""));
    }
  }
  return { kind: "chart", data: { kind: drawn, title, labels: rows.map((r) => r[0] ?? ""), series } };
}

export function parseCallout(args: string, body: readonly string[]): Block {
  const [first = "", ...rest] = args.split(/\s+/).filter(Boolean), named = CALLOUTS.find((k) => k === first.toLowerCase());
  if (first && !named && /^[a-z]+$/.test(first)) return broken(REPORT_WORD.callout, REPORT_WORD.calloutKind(first));
  const titleWords = named ? rest : [first, ...rest].filter(Boolean);
  if (!body.join("").trim() && !titleWords.length) return broken(REPORT_WORD.callout, REPORT_WORD.emptyBlock);
  return { kind: "callout", tone: named ?? "note", title: titleWords.length ? titleWords.join(" ") : null, body };
}

function foldHolds(body: readonly string[]): CalloutKind | null {
  const tones = body.map((line) => /^\s*(`{3,}|~{3,})\s*lina:callout\s+(decision|warning)\b/i.exec(line)?.[2]?.toLowerCase());
  return tones.includes("warning") ? "warning" : tones.includes("decision") ? "decision" : null;
}

export function BlockView({ block, children }: { block: Exclude<Block, { kind: "broken" }>; children?: ComponentChildren }): VNode {
  if (block.kind === "chart") return <Chart data={block.data} />;
  if (block.kind === "mermaid") return <MermaidBlock source={block.source} />;
  if (block.kind === "callout") {
    return <aside class="report-callout" data-tone={block.tone} aria-label={block.title ?? REPORT_WORD.calloutWord[block.tone]}>{block.tone === "note" ? null : <WarnIcon />}<p class="report-callout-head"><span class="report-callout-word">{REPORT_WORD.calloutWord[block.tone]}</span>{block.title ? <>{SEP}<span class="report-callout-title">{block.title}</span></> : null}</p>{block.body.join("").trim() ? <div class="report-callout-body">{children}</div> : null}</aside>;
  }
  return <details class="report-fold" data-holds={block.holds ?? undefined}><summary><span class="report-fold-title">{block.title}</span>{block.holds ? <span class="report-fold-mark" data-tone={block.holds}>{REPORT_WORD.foldHolds(REPORT_WORD.calloutWord[block.holds])}</span> : null}</summary><div class="report-fold-body">{children}</div></details>;
}

export const blockFence = (inner: (lines: readonly string[]) => VNode[]): DocRules["fence"] => (info, body, key) => {
  const block = parseBlock(info, body);
  if (!block) return null;
  if (block.kind === "broken") return <BrokenBlock key={key} kind={block.name} error={block.error} source={[`\`\`\`${info}`, ...body, "```"].join("\n")} />;
  return <BlockView key={key} block={block}>{block.kind === "fold" || block.kind === "callout" ? inner(block.body) : null}</BlockView>;
};
