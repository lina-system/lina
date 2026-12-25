import { useEffect, useRef, useState } from "preact/hooks";
import { PAIR_CHECKS, type PairCheck, type PairResult } from "../../client/src/data/source";
import type { Store } from "../../client/src/data/store";
import { PAIR_WORD as P, W } from "../../client/src/words";
import { Pill } from "./screens/settings-parts";
import { keepToken } from "./token-entry";

const TONE = { done: "done", failed: "failed", skipped: "neutral" } as const;

/**
 * `connected` reads the token of a device that is signed in already: that sign-in is replaced only when the person says so.
 * `onKept` takes this screen away, unless the app starts again: then it stands until the new page does.
 */
export function PairEntry({ store, code, connected, onKept, onLeave }: { store: Store; code: string; connected: () => string | null; onKept: (token: string) => void; onLeave: () => void }) {
  // The sign-in the person agreed to replace. Each try asks about any other one.
  const agreed = useRef<string | null>(null), mustAsk = () => { const token = connected(); return token !== null && token !== agreed.current; };
  // A code counts once, so its answer is held while the person is asked about a sign-in stored meanwhile.
  const redeemed = useRef<PairResult | null>(null);
  const [asking, setAsking] = useState(mustAsk), [tries, setTries] = useState(0), [failed, setFailed] = useState<PairCheck | null>(null), [unkept, setUnkept] = useState(false), [storing, setStoring] = useState(false);
  useEffect(() => {
    if (asking) return;
    let current = true;
    void Promise.resolve(redeemed.current ?? store.source.pair(code)).then((result) => {
      // Another QR opened meanwhile replaced this screen, and its sign-in is the one that counts.
      if (!current) return;
      if (!result.ok) return setFailed(result.check);
      redeemed.current = result;
      if (mustAsk()) return setAsking(true);
      setStoring(true);
      // A paired token is a new one, so no chat held here is its own.
      // The answer still holds, and the next try asks about a sign-in that came between.
      void keepToken(store, result.data.token, null, onKept, (problem) => { setStoring(false); if (problem === "overtaken") setTries((count) => count + 1); else setUnkept(true); });
    });
    return () => { current = false; };
  }, [asking, tries]);
  const heading = useRef<HTMLHeadingElement>(null);
  // Each answer takes the pressed button away, and focus with it.
  useEffect(() => heading.current?.focus(), [asking, failed, unkept, storing]);
  const leave = <button type="button" class="settings-plain" onClick={onLeave} data-testid="pair-leave">{connected() === null ? P.typeToken : asking ? W.cancel : W.close}</button>;
  if (asking) return (
    <section class="token-entry" data-testid="pair-entry">
      <h1 ref={heading} tabIndex={-1} class="large-title">{P.connected}</h1>
      <p>{P.replaceLoss}</p>
      <div class="pair-actions"><button type="button" class="settings-save" onClick={() => { agreed.current = connected(); setAsking(false); }} data-testid="pair-replace">{P.replace}</button>{leave}</div>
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
            {failed === "code" ? null : <button type="button" class="settings-save" onClick={() => { setFailed(null); setAsking(mustAsk()); setTries(tries + 1); }}>{W.retry}</button>}
            {leave}
          </div>
        </>
      ) : unkept ? <><p class="write-error" role="alert">{W.appTokenUnkept}</p><div class="pair-actions">{leave}</div></>
        // Once the token is being stored, leaving could no longer keep it out.
        : <><p role="status">{P.pairing}</p>{storing ? null : <div class="pair-actions">{leave}</div>}</>}
    </section>
  );
}
