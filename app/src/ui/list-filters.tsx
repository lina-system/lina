import type { RefObject } from "preact";
import type { Model } from "../model";
import "./list-filters.css";

export const waitingCount = (model: Model) => model.todoList.groups.reduce((n, group) =>
  n + group.rows.filter(row => row.kind === "question" || row.dueToday).length, 0);

export function ListFilters({ name, labels, active, onPick, count, className = "underline-tabs", activeRef }: {
  name: string; labels: readonly string[]; active: number; onPick(index: number, keyboard: boolean): void; count?: number; className?: string; activeRef?: RefObject<HTMLButtonElement | null>;
}) {
  return <div class={className} role="radiogroup" aria-label={name}>
    {labels.map((label, index) => <button key={label} ref={index === active ? activeRef : undefined} type="button" role="radio" aria-checked={index === active} tabIndex={index === active ? 0 : -1}
      onKeyDown={e => {
        const by = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
        if (!by) return;
        e.preventDefault();
        (e.currentTarget.parentElement?.children[(index + by + labels.length) % labels.length] as HTMLButtonElement)?.focus();
        onPick((index + by + labels.length) % labels.length, true);
      }} onClick={event => onPick(index, event.detail === 0)}>{label}{index === 1 && count !== undefined && <small>{count}</small>}</button>)}
  </div>;
}
