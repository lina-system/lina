import type { Model } from "../model";

export const waitingCount = (model: Model) => model.todoList.groups.reduce((n, group) =>
  n + group.rows.filter(row => row.kind === "question" || row.dueToday).length, 0);

export function ListFilters({ name, labels, active, onPick, count, className }: {
  name: string; labels: readonly string[]; active: number; onPick(index: number): void; count?: number; className: string;
}) {
  return <div class={className} role="radiogroup" aria-label={name}>
    {labels.map((label, index) => <button key={label} type="button" role="radio" aria-checked={index === active} tabIndex={index === active ? 0 : -1}
      onKeyDown={e => {
        const by = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
        if (!by) return;
        e.preventDefault();
        (e.currentTarget.parentElement?.children[(index + by + labels.length) % labels.length] as HTMLButtonElement)?.focus();
        onPick((index + by + labels.length) % labels.length);
      }} onClick={() => onPick(index)}>{label}{index === 1 && count !== undefined && <small>{count}</small>}</button>)}
  </div>;
}
