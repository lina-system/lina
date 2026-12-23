import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { W } from "../../../client/src/words";
import { readToken } from "../../../client/src/data/token";
import { reloadKeepingDrafts } from "../kept-drafts";
import { useActions } from "./actions";
import { useApp, useResize } from "./parts";

const entryOf = (page: Document) => page.querySelector('script[type="module"][src]')?.getAttribute("src") ?? null;

/** The entry script's name holds its hash, so another name in the served page is another build. */
async function newBuildServed(): Promise<boolean> {
  try {
    const response = await fetch(import.meta.env.BASE_URL, { cache: "no-store" });
    if (!response.ok) return false;
    const served = entryOf(new DOMParser().parseFromString(await response.text(), "text/html"));
    return served !== null && served !== entryOf(document);
  } catch { return false; }
}

/** An open tab asks when it comes back to the front and at every live connection, since a deploy breaks the last one. */
export function UpdateOffer({ covered }: { covered: boolean }) {
  // Read once, while the drafts here can only be this sign-in's: another window may store another one later.
  const { store } = useApp(), [token] = useState(() => readToken()), actions = useActions(), [ready, setReady] = useState(false), [saving, setSaving] = useState(false);
  useEffect(() => {
    if (ready || !import.meta.env.PROD) return;
    let current = true;
    const check = () => { if (document.visibilityState === "visible") void newBuildServed().then((found) => { if (current && found) setReady(true); }); };
    check();
    document.addEventListener("visibilitychange", check);
    window.addEventListener("pageshow", check);
    return () => { current = false; document.removeEventListener("visibilitychange", check); window.removeEventListener("pageshow", check); };
  }, [ready, store.connections]);
  // A phone's lists end above the offer (app.css). A notice that covers it for a moment leaves them where they are.
  const offer = useRef<HTMLDivElement>(null);
  useResize(() => offer.current, () => { if (offer.current) document.documentElement.style.setProperty("--offer-height", `${offer.current.offsetHeight}px`); }, [ready, covered]);
  useLayoutEffect(() => () => { document.documentElement.style.removeProperty("--offer-height"); }, []);
  if (!ready || covered) return null;
  const update = async () => {
    setSaving(true);
    const held = await reloadKeepingDrafts(store, token);
    setSaving(false);
    actions.note({ busy: W.updateBusy, unsaved: W.updateUnsaved, failed: W.updateFailed, stopped: W.updateStopped }[held]);
  };
  return <div ref={offer} class="toast update-offer" role="status" data-testid="update-offer"><span>{W.updateReady}</span><button type="button" class="toast-undo" disabled={saving} onClick={() => void update()}>{W.updateNow}</button></div>;
}
