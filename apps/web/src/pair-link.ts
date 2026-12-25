import { useEffect, useState } from "preact/hooks";
import { stayHere } from "./router";

// The fragment is the one part of an address that no request carries, so a pairing code travels there alone (lina#1202).
const MARK = "#pair=";
let code: string | null = null;
const watchers = new Set<() => void>();

export const pairAddress = (pairingCode: string) => `${window.location.origin}${import.meta.env.BASE_URL}${MARK}${pairingCode}`;

/** A scanned and a typed code are redeemed on the same screen. */
export function setPairCode(next: string | null): void {
  code = next;
  for (const watcher of watchers) watcher();
}

/** The code of the QR opened last, for an answer that comes after its own screen went. */
export const currentPairCode = () => code;

function takeCode(dropAddress: () => void): void {
  if (!window.location.hash.startsWith(MARK)) return;
  const taken = window.location.hash.slice(MARK.length);
  dropAddress();
  setPairCode(taken);
}

/** Bound before anything else reads the address: the router keeps each address it sees in session storage. */
export function bindPairLink(): () => void {
  const whileRunning = () => takeCode(stayHere);
  takeCode(() => window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search));
  window.addEventListener("popstate", whileRunning, true);
  window.addEventListener("hashchange", whileRunning, true);
  return () => {
    window.removeEventListener("popstate", whileRunning, true);
    window.removeEventListener("hashchange", whileRunning, true);
    setPairCode(null);
  };
}

export function usePairCode(): readonly [code: string | null, drop: () => void] {
  const [, redraw] = useState(0);
  useEffect(() => {
    const watcher = () => redraw((count) => count + 1);
    watchers.add(watcher);
    return () => void watchers.delete(watcher);
  }, []);
  return [code, () => setPairCode(null)];
}
