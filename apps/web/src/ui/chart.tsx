import { useRef, useState } from "preact/hooks";
import { LOCALE, REPORT_WORD } from "../../../client/src/words";
import { useResize } from "./parts";

export type ChartKind = "bar" | "line" | "donut" | "stacked";
export interface ChartSeries { readonly name: string; readonly values: readonly number[]; }
export interface ChartData { readonly kind: ChartKind; readonly title: string | null; readonly labels: readonly string[]; readonly series: readonly ChartSeries[]; }
export const MAX_SERIES = 4;

const HEIGHT = 220, PAD = { top: 12, right: 12, bottom: 28, left: 44 };

function useWidth(): [{ current: HTMLDivElement | null }, number] {
  const ref = useRef<HTMLDivElement | null>(null), [width, setWidth] = useState(560);
  useResize(() => ref.current, () => { const w = ref.current?.getBoundingClientRect().width ?? 0; if (w > 0) setWidth(Math.max(240, Math.round(w))); });
  return [ref, width];
}

export const chartNumber = (value: number) => value.toLocaleString(LOCALE, { maximumFractionDigits: 2 });

function niceMax(value: number): number {
  if (value <= 0) return 1;
  const power = 10 ** Math.floor(Math.log10(value));
  return ([1, 2, 2.5, 5, 10].find((e) => e * power >= value) ?? 10) * power;
}

const describe = (data: ChartData) =>
  [data.title, `${REPORT_WORD.chartKinds[data.kind]} ${REPORT_WORD.chart}`, data.labels.map((l, i) => `${l} ${data.series.map((s) => chartNumber(s.values[i] ?? 0)).join("/")}`).join(", ")].filter(Boolean).join(": ");

export function Chart({ data }: { data: ChartData }) {
  if (data.labels.length === 1) {
    return (
      <figure class="chart chart-stats" data-kind="stat">
        {data.title ? <figcaption class="chart-title">{data.title}</figcaption> : null}
        <dl class="chart-stat-row">{data.series.map((s) => <div key={s.name} class="chart-stat"><dt>{data.series.length > 1 ? s.name : (data.labels[0] ?? s.name)}</dt><dd>{chartNumber(s.values[0] ?? 0)}</dd></div>)}</dl>
      </figure>
    );
  }
  // One series of plain amounts reads faster as rows: the name, its share of the largest as a track, the number.
  const rows = data.kind === "bar" && data.series.length === 1 && data.series[0].values.every((v) => v >= 0);
  return <figure class={rows ? "chart chart-rows" : "chart"} data-kind={data.kind}>{data.title ? <figcaption class="chart-title">{data.title}</figcaption> : null}{rows ? <Rows data={data} /> : data.kind === "donut" ? <Donut data={data} /> : <Axes data={data} />}<Legend data={data} /></figure>;
}

function Rows({ data }: { data: ChartData }) {
  const values = data.series[0].values, most = Math.max(...values) || 1;
  return <ul class="chart-row-list">{data.labels.map((label, i) => <li key={i}><span class="chart-row-name">{label}</span><span class="chart-track" aria-hidden="true"><span class="chart-fill" style={{ width: `${((values[i] ?? 0) / most) * 100}%` }} /></span><span class="chart-row-value">{chartNumber(values[i] ?? 0)}</span></li>)}</ul>;
}

function Legend({ data }: { data: ChartData }) {
  const donut = data.kind === "donut", names = donut ? data.labels : data.series.map((s) => s.name);
  if (!donut && names.length < 2) return null;
  const sum = donut ? data.series[0].values.reduce((t, v) => t + Math.max(0, v), 0) : 0;
  return <ul class="chart-legend">{names.map((name, i) => <li key={i}><span class={`chart-swatch chart-s${i % (donut ? 6 : MAX_SERIES)}`} aria-hidden="true" />{name}{donut && sum > 0 ? <span class="chart-share"> {Math.round(((data.series[0].values[i] ?? 0) / sum) * 100)}%</span> : null}</li>)}</ul>;
}

function Axes({ data }: { data: ChartData }) {
  const [ref, width] = useWidth(), stacked = data.kind === "stacked";
  const totals = data.labels.map((_, i) => data.series.reduce((s, sr) => s + Math.max(0, sr.values[i] ?? 0), 0)), values = data.series.flatMap((s) => s.values);
  const top = niceMax(stacked ? Math.max(...totals) : Math.max(0, ...values)), bottom = stacked ? 0 : Math.min(0, ...values), span = top - bottom || 1;
  const plotW = width - PAD.left - PAD.right, plotH = HEIGHT - PAD.top - PAD.bottom;
  const y = (v: number) => PAD.top + plotH - ((v - bottom) / span) * plotH, slot = plotW / data.labels.length;
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((s) => bottom + s * span), every = Math.max(1, Math.ceil(data.labels.length / Math.max(1, Math.floor(plotW / 56))));
  return (
    <div class="chart-box" ref={ref}>
      <svg class="chart-svg" width={width} height={HEIGHT} viewBox={`0 0 ${width} ${HEIGHT}`} role="img" aria-label={describe(data)}>
        {ticks.map((t) => <g key={t}><line class="chart-grid" x1={PAD.left} x2={width - PAD.right} y1={y(t)} y2={y(t)} /><text class="chart-tick" x={PAD.left - 6} y={y(t) + 4} text-anchor="end">{chartNumber(t)}</text></g>)}
        {data.labels.map((l, i) => i % every ? null : <text key={i} class="chart-tick" x={PAD.left + slot * i + slot / 2} y={HEIGHT - 8} text-anchor="middle">{l.length > 10 ? `${l.slice(0, 9)}…` : l}</text>)}
        {data.kind === "line" ? data.series.map((sr, s) => (
          <g key={s} class={`chart-s${s}`}>
            <polyline class="chart-line" points={sr.values.map((v, i) => `${PAD.left + slot * i + slot / 2},${y(v)}`).join(" ")} />
            {sr.values.map((v, i) => <circle key={i} class="chart-dot" cx={PAD.left + slot * i + slot / 2} cy={y(v)} r={3} />)}
          </g>
        )) : stacked ? data.labels.map((_, i) => {
          let base = 0; const w = slot * 0.6;
          return data.series.map((sr, s) => {
            const v = Math.max(0, sr.values[i] ?? 0), rect = <rect key={`${s}-${i}`} class={`chart-mark chart-s${s}`} x={PAD.left + slot * i + (slot - w) / 2} y={y(base + v)} width={w} height={Math.max(0, y(base) - y(base + v))} />;
            base += v; return rect;
          });
        }) : data.series.map((sr, s) => sr.values.map((v, i) => {
          const g = slot * 0.72, b = g / data.series.length, x = PAD.left + slot * i + (slot - g) / 2 + b * s;
          return <rect key={`${s}-${i}`} class={`chart-mark chart-s${s}`} x={x + 1} y={y(Math.max(0, v))} width={Math.max(1, b - 2)} height={Math.max(1, Math.abs(y(v) - y(0)))} rx={2} />;
        }))}
      </svg>
    </div>
  );
}

function Donut({ data }: { data: ChartData }) {
  const values = data.series[0].values.map((v) => Math.max(0, v)), total = values.reduce((t, v) => t + v, 0), sum = total || 1, radius = 70, length = 2 * Math.PI * radius;
  let offset = 0;
  return (
    <div class="chart-box is-donut">
      <svg class="chart-svg" width={200} height={200} viewBox="0 0 200 200" role="img" aria-label={describe(data)}>
        <g transform="rotate(-90 100 100)">{values.map((v, i) => { const part = (v / sum) * length, arc = <circle key={i} class={`chart-arc chart-s${i % 6}`} cx={100} cy={100} r={radius} stroke-dasharray={`${part} ${length - part}`} stroke-dashoffset={-offset} />; offset += part; return arc; })}</g>
        <text class="chart-total" x={100} y={96} text-anchor="middle">{REPORT_WORD.total}</text><text class="chart-total-value" x={100} y={118} text-anchor="middle">{chartNumber(total)}</text>
      </svg>
    </div>
  );
}
