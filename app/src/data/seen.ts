/** The one key this device keeps, per agent, the `lastMessageAt` its conversation had when it was last shown (lina-app#514). */
export const SEEN_KEY = "lina-app:seen";

type SeenStorage = Pick<Storage, "getItem" | "setItem">;

function deviceStorage(): SeenStorage | null {
  try {
    return window.localStorage;
  } catch {
    // A private window or storage turned off: nothing can be kept.
    return null;
  }
}

/**
 * What this device last showed of each conversation: the core's `lastMessageAt` (epoch seconds, so this device's clock
 * does not matter) by agent id. A missing, malformed or unreadable value reads as nothing shown.
 */
export function readSeen(storage: SeenStorage | null = deviceStorage()): ReadonlyMap<string, number> {
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(SEEN_KEY) ?? "null");
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return new Map();
    return new Map(Object.entries(parsed).filter((entry): entry is [string, number] => typeof entry[1] === "number" && Number.isFinite(entry[1])));
  } catch {
    return new Map();
  }
}

/** Keeps `seen` on this device. A storage that is missing or refuses the write keeps nothing; the dot then returns on the next start. */
export function writeSeen(seen: ReadonlyMap<string, number>, storage: SeenStorage | null = deviceStorage()): void {
  try {
    storage?.setItem(SEEN_KEY, JSON.stringify(Object.fromEntries(seen)));
  } catch {
    // A private window, storage turned off, or a full quota: nothing is kept.
  }
}
