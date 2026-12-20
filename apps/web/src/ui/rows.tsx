import { Disclosure, useApp } from "./parts";
import { dayLabel } from "../../../client/src/time";
import { W } from "../../../client/src/words";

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
