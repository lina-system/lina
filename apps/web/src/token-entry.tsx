import { useId, useRef, useState } from "preact/hooks";
import type { Store } from "../../client/src/data/store";
import { readStorage, storageOf, writeStorage } from "../../client/src/data/storage";
import { forgetToken, headerToken, readToken, TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { PAIR_WORD, W } from "../../client/src/words";
import { WORK_ONLY } from "./mode";
import { clearKeptDrafts } from "./kept-drafts";
import { setPairCode } from "./pair-link";
import { forgetPins } from "./screens/desk";
import { clearChats } from "./screens/talk";
import { useApp } from "./ui/parts";
import { forgetToolPins } from "./views/tool-pins";

const ENTERED_KEY = "lina-app:entered";

/**
 * The one way a token enters this device, typed or paired. `before` is the token whose chats this window holds.
 * `onProblem` hears why the token does not stand here: "overtaken" when another window signed in or out meanwhile.
 */
export async function keepToken(store: Store, token: string, before: string | null, onKept: (token: string) => void, onProblem: (problem: "refused" | "unkept" | "overtaken") => void): Promise<void> {
  if (!headerToken(token)) return onProblem("refused");
  const former = readToken(), another = token !== former;
  // The old token goes first and the new one comes last, so that no window names an account in between.
  if (another) forgetToken();
  const cleared = !another ? null : clearKeptDrafts().catch((error) => console.error("the kept drafts were not removed yet", error));
  if (!writeToken(token)) {
    writeStorage(TOKEN_KEY, former, storageOf("local"));
    return onProblem("unkept");
  }
  // What the person before pinned is not shown to the next one.
  if (another && former !== null) { forgetPins(); forgetToolPins(); }
  if (token !== before) clearChats(store);
  // Going on can replace the page, which would end the clearing.
  await cleared;
  if (readToken() !== token) return onProblem("overtaken");
  writeStorage(ENTERED_KEY, "1", storageOf("session"));
  onKept(token);
  store.replaceToken();
}

/** The owner may choose any text as the app token, one shaped like a pairing code too, so the person says which they type. */
export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [typing, setTyping] = useState<"token" | "code">("token"), field = useRef<HTMLInputElement>(null), code = typing === "code", word = code ? PAIR_WORD.code : W.appToken;
  const [value, setValue] = useState(""), [problem, setProblem] = useState<"refused" | "unkept" | null>(store.denied ? "refused" : null), trimmed = value.trim();
  const [before] = useState(() => readToken()), entering = useRef(false), place = useId();
  const submit = async (event: Event) => {
    event.preventDefault();
    if (!trimmed || entering.current) return;
    if (code) return setPairCode(trimmed);
    entering.current = true;
    await keepToken(store, trimmed, before, onKept, (found) => { entering.current = false; setProblem(found === "overtaken" ? null : found); });
    entering.current = false;
  };
  const swap = () => { setTyping(code ? "token" : "code"); setValue(""); setProblem(null); field.current?.focus(); };
  return (
    <form class="token-entry" data-testid="token-entry" onSubmit={submit}>
      <p class="wordmark"><span class="brand-symbol" aria-hidden="true" />{WORK_ONLY ? W.workOnlyName : W.wordmark}</p>
      <h1 class="large-title">{word}</h1>
      <label class="note is-inline">
        <span class="visually-hidden">{word}</span>
        <input ref={field} {...(code ? { type: "text" as const } : { type: "password" as const })} aria-describedby={code ? undefined : place} value={value} placeholder={word} autoComplete="off" autoCapitalize={code ? "characters" : "none"} spellcheck={false} onInput={(e) => { setValue(e.currentTarget.value); setProblem(null); }} />
      </label>
      {code ? null : <p id={place} class="sub wrap-line">{W.appTokenPlace}</p>}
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
