import { useEffect, useRef, useState } from "preact/hooks";
import { PAIR_CHECKS, type PairCheck } from "../../client/src/data/source";
import type { Store } from "../../client/src/data/store";
import { PAIR_WORD as P, W } from "../../client/src/words";
import { Pill } from "./screens/settings-parts";
import { keepToken } from "./token-entry";

const TONE = { done: "done", failed: "failed", skipped: "neutral" } as const;

/**
 * `connected` is a device that is signed in already: its sign-in is replaced only when the person says so.
 * `onKept` takes this screen away, unless the app starts again: then it stands until the new page does.
 */
export function PairEntry({ store, code, connected, onKept, onLeave }: { store: Store; code: string; connected: boolean; onKept: (token: string) => void; onLeave: () => void }) {
  const [asking, setAsking] = useState(connected), [tries, setTries] = useState(0), [failed, setFailed] = useState<PairCheck | null>(null), [unkept, setUnkept] = useState(false);
  useEffect(() => {
    if (asking) return;
    let current = true;
    void store.source.pair(code).then((result) => {
      // Another QR opened meanwhile replaced this screen, and its sign-in is the one that counts.
      if (!current) return;
      if (!result.ok) return setFailed(result.check);
      if (keepToken(store, result.data.token, onKept)) setUnkept(true);
    });
    return () => { current = false; };
  }, [asking, tries]);
  const heading = useRef<HTMLHeadingElement>(null);
  // Each answer takes the pressed button away, and focus with it.
  useEffect(() => heading.current?.focus(), [asking, failed, unkept]);
  const leave = <button type="button" class="settings-plain" onClick={onLeave} data-testid="pair-leave">{!connected ? P.typeToken : asking ? W.cancel : W.close}</button>;
  if (asking) return (
    <section class="token-entry" data-testid="pair-entry">
      <h1 ref={heading} tabIndex={-1} class="large-title">{P.connected}</h1>
      <p>{P.replaceLoss}</p>
      <div class="pair-actions"><button type="button" class="settings-save" onClick={() => setAsking(false)} data-testid="pair-replace">{P.replace}</button>{leave}</div>
    </section>
  );
  const at = failed ? PAIR_CHECKS.indexOf(failed) : -1;
  return (
    <section class="token-entry" data-testid="pair-entry">
      <h1 ref={heading} tabIndex={-1} class="large-title">{P.title}</h1>
      {failed ? (
        <>
          <ul class="pair-checks" data-testid="pair-checks">
            {PAIR_CHECKS.map((check, index) => {
              const state = index < at ? "done" : index === at ? "failed" : "skipped";
              return <li key={check} data-state={state}><span>{P.check[check]}</span><Pill text={P.state[state]} tone={TONE[state]} /></li>;
            })}
          </ul>
          <p class="write-error" role="alert">{P.failed[failed]}</p>
          <div class="pair-actions">
            {failed === "code" ? null : <button type="button" class="settings-save" onClick={() => { setFailed(null); setTries(tries + 1); }}>{W.retry}</button>}
            {leave}
          </div>
        </>
      ) : unkept ? <><p class="write-error" role="alert">{W.appTokenUnkept}</p><div class="pair-actions">{leave}</div></>
        : <p role="status">{P.pairing}</p>}
    </section>
  );
}
