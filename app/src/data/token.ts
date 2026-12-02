/** The one key the token is kept under in this device's web storage. */
export const TOKEN_KEY = "lina-app:token";

type TokenStorage = Pick<Storage, "getItem">;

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
