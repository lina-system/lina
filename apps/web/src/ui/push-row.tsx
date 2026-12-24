import { createContext, type ComponentChildren } from "preact";
import { useContext, useEffect, useMemo, useState } from "preact/hooks";
import type { Source } from "../../../client/src/data/source";
import { Push, type OpenRequest, type PushHost, type PushState } from "../push";
import { W } from "../../../client/src/words";

export const PushCtx = createContext<Push | null>(null);

export function usePushFor(source: Source, host: PushHost, ready: Promise<void>, open: (request: OpenRequest) => void): Push {
  const [, setTick] = useState(0);
  const push = useMemo(() => new Push(source, host, () => setTick((value) => value + 1)), [source, host]);
  useEffect(() => { void ready.then(() => push.start()); }, [push]);
  useEffect(() => host.onOpen(open), [host]);
  return push;
}

// Why the switch cannot be turned on, for every state that disables it.
const LINE: Record<Exclude<PushState, "loading" | "ready" | "on">, string> = { off: W.pushCoreOff, unknown: W.pushUnknown, home: W.pushAddToHome, unsupported: W.pushUnsupported, blocked: W.pushBlocked };

/** A switch whose state was not read. Every ARIA switch without a checked value is read out as off, so this is a plain disabled button; its look is `.switch.is-unknown`. */
const UnreadSwitch = ({ lead, label }: { lead?: ComponentChildren; label: string }) => (
  <button type="button" class="push-switch" disabled data-testid="push-switch">
    {lead}<span class="push-label">{label}</span><span class="switch is-unknown" aria-hidden="true" />
  </button>
);

export function PushRow({ lead }: { lead?: ComponentChildren }) {
  const push = useContext(PushCtx);
  if (!push || push.state === "loading") return null;
  const on = push.state === "on", line = push.state === "on" || push.state === "ready" ? null : LINE[push.state];
  return (
    <div class="push-row" data-testid="push-row" data-state={push.state}>
      {push.state === "unknown" ? <UnreadSwitch lead={lead} label={W.pushRow} /> : (
        <button type="button" role="switch" class="push-switch" aria-checked={on} disabled={push.busy || line !== null} onClick={() => void (on ? push.turnOff() : push.turnOn())} data-testid="push-switch">
          {lead}<span class="push-label">{W.pushRow}</span><span class="switch" aria-hidden="true" />
        </button>
      )}
      {line ? <p class="push-line" data-testid="push-line">{line}</p> : null}
      {push.error ? <p class="write-error push-line" role="alert" data-testid="push-error">{push.error}</p> : null}
    </div>
  );
}
