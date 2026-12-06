import type { CardRow } from "../model";
import { ago, dayLabel } from "../time";
import { CardRowView, Disclosure, useApp } from "./parts";
import { W } from "../words";

export function DueDate({ day, word = null, current = false }: { day: string; word?: string | null; current?: boolean }) {
  const { model } = useApp();
  const tone = day < model.today ? " is-overdue" : day === model.today ? " is-today" : "";
  if (!word) return <span class={`trail due-date${tone}`}>{dayLabel(day)}</span>;
  return (
    <span class="trail">
      <span class="kind-word">{word}</span>
      <span class={`due-date${current ? "" : tone}`}>{dayLabel(day)}</span>
    </span>
  );
}

/**
 * The one fold under a capped group: `외 n개`, the rows it holds; choosing it opens them in place. While they are read
 * (`loading`), the same line says 불러오는 중, so nothing above it moves.
 */
export function MoreRow({ title, hidden, onOpen, loading = false, line: said }: { title: string; hidden: number; onOpen: (event: Event) => void; loading?: boolean; line?: string }) {
  const line = loading ? W.loading : (said ?? W.more(hidden));
  return (
    <li class="row more-row" aria-busy={loading ? "true" : undefined}>
      <button type="button" class="row-button" aria-expanded={false} aria-label={`${title} ${line}`} disabled={loading} onClick={onOpen}>
        <span class="lines">
          <span class="sub one-line">{line}</span>
        </span>
        <Disclosure />
      </button>
    </li>
  );
}

/**
 * A finished line: one that stands for cards whose titles read the same says how many (lina-app#168); the line of the
 * cards nothing names says it in its name already (lina-app#231), and wears no one agent's mark or card's time when its
 * cards are several agents' (lina-app#237): how many agents, and its newest card's time said as such.
 */
export function FinishedLine({ line }: { line: CardRow }) {
  const { now } = useApp();
  if (line.title !== null) return <CardRowView card={line.repeat ? { ...line, name: `${line.name} ${W.repeated(line.repeat)}` } : line} />;
  const agents = new Set((line.fold ?? [line]).map((card) => card.agent)).size;
  const when = line.endedAt === null ? null : W.newest(ago(now - line.endedAt));
  return <CardRowView card={agents > 1 ? { ...line, agent: null, sub: W.agentsCount(agents), when } : { ...line, when }} />;
}
