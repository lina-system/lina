export interface Arrival {
  readonly key: string;
  readonly ready: boolean;
  readonly size: number;
}

export interface Paced {
  readonly shown: ReadonlySet<string>;
  readonly at: number;
}

const GAP_MIN_MS = 500;
const GAP_MAX_MS = 1800;
const GAP_PER_CHAR_MS = 20;

export function gapMs(size: number): number {
  return Math.min(GAP_MAX_MS, GAP_MIN_MS + size * GAP_PER_CHAR_MS);
}

export function pace(queue: readonly Arrival[], paced: Paced, now: number): { readonly paced: Paced; readonly wake: number | null } {
  const shown = new Set(paced.shown);
  let at = paced.at;
  for (const arrival of queue) {
    if (shown.has(arrival.key)) continue;
    if (!arrival.ready) break;
    const due = at + gapMs(arrival.size);
    if (now < due) return { paced: { shown, at }, wake: due };
    shown.add(arrival.key);
    at = now;
  }
  return { paced: { shown, at }, wake: null };
}

export function flush(queue: readonly Arrival[], paced: Paced, now: number): Paced {
  const shown = new Set(paced.shown);
  for (const arrival of queue) if (arrival.ready) shown.add(arrival.key);
  return { shown, at: now };
}
