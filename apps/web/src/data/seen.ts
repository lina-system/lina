import { readStorage, storageOf, writeStorage, type StoreLike } from "../../../client/src/data/storage";

export const SEEN_KEY = "lina-app:seen";

export function nextSeen(kept: ReadonlyMap<string, number>, shown: string | null, lastMessageAt: number | null, drawn: boolean): ReadonlyMap<string, number> {
  if (!shown || lastMessageAt === null || !drawn || kept.get(shown) === lastMessageAt) return kept;
  return new Map(kept).set(shown, lastMessageAt);
}

export function readSeen(storage: StoreLike | null = storageOf("local")): ReadonlyMap<string, number> {
  try {
    const parsed: unknown = JSON.parse(readStorage(SEEN_KEY, storage) ?? "null");
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return new Map();
    return new Map(Object.entries(parsed).filter((entry): entry is [string, number] => typeof entry[1] === "number" && Number.isFinite(entry[1])));
  } catch { return new Map(); }
}

export function writeSeen(seen: ReadonlyMap<string, number>, storage: StoreLike | null = storageOf("local")): void {
  writeStorage(SEEN_KEY, JSON.stringify(Object.fromEntries(seen)), storage);
}
