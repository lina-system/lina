import { readStorage, storageOf, writeStorage, type StoreLike } from "./storage";

export const TOKEN_KEY = "lina-app:token";
/** Names one sign-in without its token, so a window can tell whether what it kept belongs to the one stored now. */
export const SIGN_IN_KEY = "lina-app:sign-in";

export function headerToken(token: string): boolean {
  for (let i = 0; i < token.length; i++) {
    const code = token.charCodeAt(i);
    if (code < 0x20 || code === 0x7f || code > 0xff) return false;
  }
  return true;
}

export const readToken = (storage: StoreLike | null = storageOf("local")) => readStorage(TOKEN_KEY, storage) || null;
export function writeToken(token: string, storage: StoreLike | null = storageOf("local")): boolean {
  const former = readToken(storage), signIn = readStorage(SIGN_IN_KEY, storage);
  if (former === token) return true;
  // No token stands while the id changes, so no other window can store its lists under the new id.
  forgetToken(storage);
  if (writeStorage(SIGN_IN_KEY, `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`, storage) && writeStorage(TOKEN_KEY, token, storage)) return true;
  // The former sign-in stays, and what a window kept belongs to it under its own name.
  writeStorage(SIGN_IN_KEY, signIn, storage);
  writeStorage(TOKEN_KEY, former, storage);
  return false;
}
export const forgetToken = (storage: StoreLike | null = storageOf("local")) => { writeStorage(TOKEN_KEY, null, storage); };
