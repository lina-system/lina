import { WORK_ONLY } from "../../../web/src/mode";
import { APP_BUILD } from "../../../web/src/version";
import { HttpSource } from "./http-source";
import type { Source } from "./source";
import { readStorage, writeStorage } from "./storage";

export interface StoredRoute { readonly data: unknown; readonly receivedAt?: number; }
export interface StoredSnapshot { readonly cursor: string; readonly owner: string | null; readonly routes: Readonly<Record<string, StoredRoute>>; }
/** `clear(true)` spares the copy of a sign-in that took this one's place. */
export interface StoredCopy { load(): StoredSnapshot | null; save(snapshot: StoredSnapshot): void; clear(ownOnly?: boolean): void; }
export const STORED_FORMAT = 1;
export const STORED_MAX_CHARS = 2_000_000;
export type StoredMode = "work" | "full";
interface Kept extends StoredSnapshot { readonly format: number; readonly app: string; readonly mode?: StoredMode; }
export const storedMode = (workOnly: boolean = WORK_ONLY): StoredMode => (workOnly ? "work" : "full");
export const storedKey = (origin: string, workOnly: boolean = WORK_ONLY) => `lina-app:stored:${origin}${workOnly ? ":work" : ""}`;
export interface StoredOptions { readonly storage?: () => Pick<Storage, "getItem" | "setItem" | "removeItem">; readonly origin?: string; readonly app?: string; readonly workOnly?: boolean; }

export function storedCopy(source: Source, options: StoredOptions = {}): StoredCopy | null {
  if (!(source instanceof HttpSource)) return null;
  const store = () => { try { return (options.storage ?? (() => window.localStorage))(); } catch { return null; } };
  const workOnly = options.workOnly ?? WORK_ONLY, mode = storedMode(workOnly);
  const key = storedKey(options.origin ?? window.location.origin, workOnly), app = options.app ?? APP_BUILD;
  const clear = () => { writeStorage(key, null, store()); };
  return {
    load() {
      if (!source.mayKeep()) { clear(); return null; }
      let kept: Partial<Kept> | null;
      try { const text = readStorage(key, store()); kept = text === null ? null : (JSON.parse(text) as Partial<Kept>); } catch { clear(); return null; }
      if (kept === null) return null;
      const keptMode: StoredMode = kept.mode === "work" ? "work" : "full";
      if (kept.format !== STORED_FORMAT || kept.app !== app || keptMode !== mode || typeof kept.cursor !== "string" || typeof kept.routes !== "object" || kept.routes === null) { clear(); return null; }
      return { cursor: kept.cursor, owner: typeof kept.owner === "string" ? kept.owner : null, routes: kept.routes };
    },
    save(snapshot) {
      // An answer to the former sign-in can still come after another one was stored (lina#1202).
      if (!source.mayKeep()) return;
      const text = JSON.stringify({ format: STORED_FORMAT, app, mode, ...snapshot } satisfies Kept);
      if (text.length > STORED_MAX_CHARS || !writeStorage(key, text, store())) clear();
    },
    clear(ownOnly = false) { if (!ownOnly || !source.replaced()) clear(); },
  };
}
