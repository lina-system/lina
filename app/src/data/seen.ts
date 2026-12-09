export const SEEN_KEY = "lina-app:seen";

export function nextSeen(kept: ReadonlyMap<string, number>, shown: string | null, lastMessageAt: number | null, drawn: boolean): ReadonlyMap<string, number> {
  if (!shown || lastMessageAt === null || !drawn || kept.get(shown) === lastMessageAt) return kept;
  return new Map(kept).set(shown, lastMessageAt);
}

type SeenStorage = Pick<Storage, "getItem" | "setItem">;

function deviceStorage(): SeenStorage | null {
  try {
    return window.localStorage;
  } catch {

    return null;
  }
}

export function readSeen(storage: SeenStorage | null = deviceStorage()): ReadonlyMap<string, number> {
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(SEEN_KEY) ?? "null");
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return new Map();
    return new Map(Object.entries(parsed).filter((entry): entry is [string, number] => typeof entry[1] === "number" && Number.isFinite(entry[1])));
  } catch {
    return new Map();
  }
}

export function writeSeen(seen: ReadonlyMap<string, number>, storage: SeenStorage | null = deviceStorage()): void {
  try {
    storage?.setItem(SEEN_KEY, JSON.stringify(Object.fromEntries(seen)));
  } catch {
    // A private window, storage turned off, or a full quota: nothing is kept.
  }
}
