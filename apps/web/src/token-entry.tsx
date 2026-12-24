import { useRef, useState } from "preact/hooks";
import type { Store } from "../../client/src/data/store";
import { readStorage, storageOf, writeStorage } from "../../client/src/data/storage";
import { headerToken, readToken, writeToken } from "../../client/src/data/token";
import { PAIR_WORD, W } from "../../client/src/words";
import { clearKeptDrafts } from "./kept-drafts";
import { setPairCode } from "./pair-link";
import { clearChats } from "./screens/talk";
import { useApp } from "./ui/parts";

const ENTERED_KEY = "lina-app:entered";

/** The one way a token enters this device, typed or paired. `before` is the token whose chats this window holds. It returns why the token was not kept. */
export function keepToken(store: Store, token: string, before: string | null, onKept: (token: string) => void): "refused" | "unkept" | null {
  if (!headerToken(token)) return "refused";
  // Before the token is stored, so that no window ever finds the new one beside the old account's name.
  if (token !== readToken()) void clearKeptDrafts().catch((error) => console.error("the kept drafts were not removed", error));
  if (!writeToken(token)) return "unkept";
  if (token !== before) clearChats(store);
  writeStorage(ENTERED_KEY, "1", storageOf("session"));
  onKept(token);
  store.replaceToken();
  return null;
}

/** The owner may choose any text as the app token, one shaped like a pairing code too, so the person says which they type. */
export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [typing, setTyping] = useState<"token" | "code">("token"), field = useRef<HTMLInputElement>(null), code = typing === "code", word = code ? PAIR_WORD.code : W.appToken;
  const [value, setValue] = useState(""), [problem, setProblem] = useState<"refused" | "unkept" | null>(store.denied ? "refused" : null), trimmed = value.trim();
  const [before] = useState(() => readToken());
  const submit = (event: Event) => {
    event.preventDefault();
    if (!trimmed) return;
    if (code) setPairCode(trimmed); else setProblem(keepToken(store, trimmed, before, onKept));
  };
  const swap = () => { setTyping(code ? "token" : "code"); setValue(""); setProblem(null); field.current?.focus(); };
  return (
    <form class="token-entry" data-testid="token-entry" onSubmit={submit}>
      <h1 class="large-title">{word}</h1>
      <label class="note is-inline">
        <span class="visually-hidden">{word}</span>
        <input ref={field} {...(code ? { type: "text" as const } : { type: "password" as const })} value={value} placeholder={word} autoComplete="off" autoCapitalize={code ? "characters" : "none"} spellcheck={false} onInput={(e) => { setValue(e.currentTarget.value); setProblem(null); }} />
      </label>
      <div class="pair-actions">
        <button type="submit" class="settings-save" disabled={!trimmed}>{W.enter}</button>
        <button type="button" class="settings-plain" onClick={swap} data-testid="entry-swap">{code ? PAIR_WORD.typeToken : PAIR_WORD.typeCode}</button>
      </div>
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
