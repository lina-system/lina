export type StoreLike = Pick<Storage, "getItem" | "setItem"> & Partial<Pick<Storage, "removeItem">>;

export function storageOf(kind: "local" | "session"): StoreLike | null {
  try { return kind === "local" ? window.localStorage : window.sessionStorage; } catch { return null; }
}

export function readStorage(key: string, storage: StoreLike | null = storageOf("local")): string | null {
  try { return storage?.getItem(key) ?? null; } catch { return null; }
}

export function writeStorage(key: string, value: string | null, storage: StoreLike | null = storageOf("local")): boolean {
  if (!storage) return false;
  try {
    if (value === null) storage.removeItem?.(key);
    else storage.setItem(key, value);
    return true;
  } catch { return false; }
}

export function readJson<T>(kind: "local" | "session", key: string, fallback: T): T {
  try {
    const raw = readStorage(key, storageOf(kind));
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch { return fallback; }
}

export function writeJson(kind: "local" | "session", key: string, value: unknown): void {
  writeStorage(key, value ? JSON.stringify(value) : null, storageOf(kind));
}
