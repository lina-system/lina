import { useRef, useState } from "preact/hooks";
import type { Store } from "../../client/src/data/store";
import { forgetToken, headerToken, readToken, writeToken } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { clearKeptDrafts } from "./kept-drafts";
import { clearChats } from "./screens/talk";

export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [value, setValue] = useState(""), [unkept, setUnkept] = useState(false), [refused, setRefused] = useState(store.denied), trimmed = value.trim();
  const [before] = useState(() => readToken()), entering = useRef(false);
  const submit = async (event: Event) => {
    event.preventDefault();
    if (!trimmed || entering.current) return;
    if (!headerToken(trimmed)) { setRefused(true); setUnkept(false); return; }
    if (trimmed !== before) clearChats(store);
    // The old token goes first and the new one comes last, so that no window names an account in between.
    const another = trimmed !== readToken();
    if (another) forgetToken();
    const cleared = !another ? null : clearKeptDrafts().catch((error) => console.error("the kept drafts were not removed yet", error));
    if (!writeToken(trimmed)) { setUnkept(true); setRefused(false); return; }
    if (cleared) {
      // Going on can replace the page, which would end the clearing.
      entering.current = true;
      await cleared;
      entering.current = false;
      // Another window signed in or out meanwhile.
      if (readToken() !== trimmed) return;
    }
    onKept(trimmed);
    store.replaceToken();
  };
  return (
    <form class="token-entry" data-testid="token-entry" onSubmit={submit}>
      <h1 class="large-title">{W.appToken}</h1>
      <label class="note is-inline">
        <span class="visually-hidden">{W.appToken}</span>
        <input type="password" value={value} placeholder={W.appToken} autoComplete="off" autoCapitalize="none" spellcheck={false} onInput={(e) => { setValue(e.currentTarget.value); setUnkept(false); setRefused(false); }} />
      </label>
      <button type="submit" class="text-button" disabled={!trimmed}>{W.enter}</button>
      {unkept || refused ? <p class="write-error" role="alert">{unkept ? W.appTokenUnkept : W.appTokenRefused}</p> : null}
    </form>
  );
}
