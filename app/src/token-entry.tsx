import { useState } from "preact/hooks";
import type { Store } from "./data/store";
import { writeToken } from "./data/token";
import { W } from "./words";

/** The screen a live core shows until this device keeps an app token (lina-app#298). */
export function TokenEntry({ store, onKept }: { store: Store; onKept: (token: string) => void }) {
  const [value, setValue] = useState("");
  const [unkept, setUnkept] = useState(false);
  const trimmed = value.trim();
  return (
    <form
      class="token-entry"
      data-testid="token-entry"
      onSubmit={(event) => {
        event.preventDefault();
        if (!trimmed) return;
        if (!writeToken(trimmed)) {
          setUnkept(true);
          return;
        }
        onKept(trimmed);
        store.credentialTaken();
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
          }}
        />
      </label>
      <button type="submit" class="text-button" disabled={!trimmed}>
        {W.enter}
      </button>
      {unkept ? (
        <p class="write-error" role="alert">
          {W.appTokenUnkept}
        </p>
      ) : null}
    </form>
  );
}
