import { useEffect, useState } from "preact/hooks";

// The fragment is the one part of an address that no request carries, so a pairing code travels there alone (lina#1202).
const MARK = "#pair=";
let code: string | null = null;
const watchers = new Set<() => void>();

export const pairAddress = (pairingCode: string) => `${window.location.origin}${import.meta.env.BASE_URL}${MARK}${pairingCode}`;

function setCode(next: string | null): void {
  code = next;
  for (const watcher of watchers) watcher();
}

function takeCode(): void {
  if (!window.location.hash.startsWith(MARK)) return;
  const taken = window.location.hash.slice(MARK.length);
  window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search);
  setCode(taken);
}

/** Bound before anything else reads the address: the router keeps each address it sees in session storage. */
export function bindPairLink(): () => void {
  takeCode();
  window.addEventListener("popstate", takeCode, true);
  window.addEventListener("hashchange", takeCode, true);
  return () => {
    window.removeEventListener("popstate", takeCode, true);
    window.removeEventListener("hashchange", takeCode, true);
    setCode(null);
  };
}

export function usePairCode(): readonly [code: string | null, drop: () => void] {
  const [, redraw] = useState(0);
  useEffect(() => {
    const watcher = () => redraw((count) => count + 1);
    watchers.add(watcher);
    return () => void watchers.delete(watcher);
  }, []);
  return [code, () => setCode(null)];
}
