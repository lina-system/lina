import { WORK_ONLY } from "../mode";
import { APP_BUILD } from "../version";
import { HttpSource } from "./http-source";
import type { Source } from "./source";

export interface StoredRoute {
  readonly data: unknown;
  readonly receivedAt?: number;
}

export interface StoredSnapshot {
  readonly cursor: string;
  readonly owner: string | null;
  readonly routes: Readonly<Record<string, StoredRoute>>;
}

export interface StoredCopy {
  load(): StoredSnapshot | null;
  save(snapshot: StoredSnapshot): void;
  clear(): void;
}

export const STORED_FORMAT = 1;

export const STORED_MAX_CHARS = 2_000_000;

export type StoredMode = "work" | "full";

interface Kept extends StoredSnapshot {
  readonly format: number;
  readonly app: string;

  readonly mode?: StoredMode;
}

export function storedMode(workOnly: boolean = WORK_ONLY): StoredMode {
  return workOnly ? "work" : "full";
}

export function storedKey(origin: string, workOnly: boolean = WORK_ONLY): string {
  const key = `lina-app:stored:${origin}`;
  return workOnly ? `${key}:work` : key;
}

export interface StoredOptions {

  readonly storage?: () => Pick<Storage, "getItem" | "setItem" | "removeItem">;
  readonly origin?: string;
  readonly app?: string;

  readonly workOnly?: boolean;
}

export function storedCopy(source: Source, options: StoredOptions = {}): StoredCopy | null {
  if (!(source instanceof HttpSource)) return null;
  const storage = options.storage ?? (() => window.localStorage);
  const workOnly = options.workOnly ?? WORK_ONLY;
  const mode = storedMode(workOnly);
  const key = storedKey(options.origin ?? window.location.origin, workOnly);
  const app = options.app ?? APP_BUILD;
  const remove = () => {
    try {
      storage().removeItem(key);
    } catch {
      // Storage that cannot be reached holds nothing to remove.
    }
  };
  return {
    load() {
      let kept: Partial<Kept> | null;
      try {
        const text = storage().getItem(key);
        kept = text === null ? null : (JSON.parse(text) as Partial<Kept>);
      } catch {

        remove();
        return null;
      }
      if (kept === null) return null;
      const keptMode: StoredMode = kept.mode === "work" ? "work" : "full";
      if (kept.format !== STORED_FORMAT || kept.app !== app || keptMode !== mode || typeof kept.cursor !== "string" || typeof kept.routes !== "object" || kept.routes === null) {
        remove();
        return null;
      }
      return { cursor: kept.cursor, owner: typeof kept.owner === "string" ? kept.owner : null, routes: kept.routes };
    },
    save(snapshot) {
      const text = JSON.stringify({ format: STORED_FORMAT, app, mode, ...snapshot } satisfies Kept);
      if (text.length > STORED_MAX_CHARS) {
        remove();
        return;
      }
      try {
        storage().setItem(key, text);
      } catch {

        remove();
      }
    },
    clear: remove,
  };
}
