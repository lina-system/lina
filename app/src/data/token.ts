/** The one key the token is kept under in this device's web storage. */
export const TOKEN_KEY = "lina-app:token";

/** True when every code unit of `token` is Latin-1 without ASCII control characters, so the browser can put it in a header. */
export function headerToken(token: string): boolean {
  for (let i = 0; i < token.length; i++) {
    const code = token.charCodeAt(i);
    if (code < 0x20 || code === 0x7f || code > 0xff) return false;
  }
  return true;
}

type TokenStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

function deviceStorage(): TokenStorage | null {
  try {
    return window.localStorage;
  } catch {
    // A private window or storage turned off: no token can be kept.
    return null;
  }
}

/** The token kept on this device (its entry is lina-app#298), or null when there is none. */
export function readToken(storage: TokenStorage | null = deviceStorage()): string | null {
  try {
    return storage?.getItem(TOKEN_KEY) || null;
  } catch {
    return null;
  }
}

/** Keeps `token` on this device. False when storage is missing or refuses the write, and the previous value stays. */
export function writeToken(token: string, storage: TokenStorage | null = deviceStorage()): boolean {
  if (!storage) return false;
  try {
    storage.setItem(TOKEN_KEY, token);
    return true;
  } catch {
    // A private window, storage turned off, or a full quota: the token cannot be kept.
    return false;
  }
}

/** Drops the token kept on this device. Missing storage has nothing to drop. */
export function forgetToken(storage: TokenStorage | null = deviceStorage()): void {
  try {
    storage?.removeItem(TOKEN_KEY);
  } catch {
    // A private window or storage turned off: nothing is kept to drop.
  }
}
