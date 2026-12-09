export const TOKEN_KEY = "lina-app:token";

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

    return null;
  }
}

export function readToken(storage: TokenStorage | null = deviceStorage()): string | null {
  try {
    return storage?.getItem(TOKEN_KEY) || null;
  } catch {
    return null;
  }
}

export function writeToken(token: string, storage: TokenStorage | null = deviceStorage()): boolean {
  if (!storage) return false;
  try {
    storage.setItem(TOKEN_KEY, token);
    return true;
  } catch {

    return false;
  }
}

export function forgetToken(storage: TokenStorage | null = deviceStorage()): void {
  try {
    storage?.removeItem(TOKEN_KEY);
  } catch {
    // A private window or storage turned off: nothing is kept to drop.
  }
}
