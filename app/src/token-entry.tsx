import { useState } from "preact/hooks";
import type { Store } from "./data/store";
import { headerToken, writeToken } from "./data/token";
import { W } from "./words";

/** The screen a live core shows until this device keeps an app token (lina-app#298). */
export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [value, setValue] = useState("");
  const [unkept, setUnkept] = useState(false);
  const [refused, setRefused] = useState(store.denied);
  const trimmed = value.trim();
  return (
    <form
      class="token-entry"
      data-testid="token-entry"
      onSubmit={(event) => {
        event.preventDefault();
        if (!trimmed) return;
        if (!headerToken(trimmed)) {
          setRefused(true);
          setUnkept(false);
          return;
        }
        if (!writeToken(trimmed)) {
          setUnkept(true);
          setRefused(false);
          return;
        }
        onKept(trimmed);
        store.replaceToken();
      }}
    >
      <h1 class="large-title">{W.appToken}</h1>
      <label class="note is-inline">
        <span class="visually-hidden">{W.appToken}</span>
        <input
          type="password"
          value={value}
          placeholder={W.appTokenAsk}
          autoComplete="off"
          autoCapitalize="none"
          spellcheck={false}
          onInput={(event) => {
            setValue(event.currentTarget.value);
            setUnkept(false);
            setRefused(false);
          }}
        />
      </label>
      <button type="submit" class="text-button" disabled={!trimmed}>
        {W.enter}
      </button>
      {unkept || refused ? (
        <p class="write-error" role="alert">
          {unkept ? W.appTokenUnkept : W.appTokenRefused}
        </p>
      ) : null}
    </form>
  );
}
