import { useState } from "preact/hooks";
import type { Store } from "../../client/src/data/store";
import { readStorage, storageOf, writeStorage } from "../../client/src/data/storage";
import { headerToken, writeToken } from "../../client/src/data/token";
import { PAIR_WORD, W } from "../../client/src/words";
import { useApp } from "./ui/parts";

const ENTERED_KEY = "lina-app:entered";

/** The one way a token enters this device, typed or paired. It returns why the token was not kept. */
export function keepToken(store: Store, token: string, onKept: (token: string) => void): "refused" | "unkept" | null {
  if (!headerToken(token)) return "refused";
  if (!writeToken(token)) return "unkept";
  writeStorage(ENTERED_KEY, "1", storageOf("session"));
  onKept(token);
  store.replaceToken();
  return null;
}

export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [value, setValue] = useState(""), [problem, setProblem] = useState<"refused" | "unkept" | null>(store.denied ? "refused" : null), trimmed = value.trim();
  const submit = (event: Event) => {
    event.preventDefault();
    if (trimmed) setProblem(keepToken(store, trimmed, onKept));
  };
  return (
    <form class="token-entry" data-testid="token-entry" onSubmit={submit}>
      <h1 class="large-title">{W.appToken}</h1>
      <label class="note is-inline">
        <span class="visually-hidden">{W.appToken}</span>
        <input type="password" value={value} placeholder={W.appToken} autoComplete="off" autoCapitalize="none" spellcheck={false} onInput={(e) => { setValue(e.currentTarget.value); setProblem(null); }} />
      </label>
      <button type="submit" class="text-button" disabled={!trimmed}>{W.enter}</button>
      {problem ? <p class="write-error" role="alert">{problem === "unkept" ? W.appTokenUnkept : W.appTokenRefused}</p> : null}
    </form>
  );
}

/** Says once after a sign-in what a device may not do here. The core decides that by device, whatever its token. */
export function DeviceLimits() {
  const { store } = useApp(), [entered, setEntered] = useState(() => readStorage(ENTERED_KEY, storageOf("session")) !== null);
  if (!entered || store.get("settings")?.writable !== false) return null;
  const close = () => { writeStorage(ENTERED_KEY, null, storageOf("session")); setEntered(false); };
  return <div class="toast device-limits" role="status" data-testid="device-limits"><span>{PAIR_WORD.limits}</span><button type="button" class="toast-undo" onClick={close}>{PAIR_WORD.understood}</button></div>;
}
