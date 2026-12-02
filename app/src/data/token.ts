/** The one key the token is kept under in this device's web storage. */
export const TOKEN_KEY = "lina-app:token";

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

/** Keeps `token` on this device. Missing storage leaves the previous value where it was. */
export function writeToken(token: string, storage: TokenStorage | null = deviceStorage()): void {
  try {
    storage?.setItem(TOKEN_KEY, token);
  } catch {
    // A private window or storage turned off: the token cannot be kept.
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
