import { LIVE_SETTLE_MS } from "../../../client/src/data/live";
import { clockAt } from "../../../client/src/time";
import type { Store } from "../../../client/src/data/store";
import { W } from "../../../client/src/words";
import { OfflineIcon, ReconnectingIcon } from "./icons";
import { useApp } from "./parts";
import "./connection-banner.css";

const connectionLost = (store: Store, now: number) =>
  store.live === "down" || (store.offlineSince !== null && now - store.offlineSince >= LIVE_SETTLE_MS / 1000);

export function ConnectionBanner() {
  const { store, now } = useApp();
  if (store.lastOk === null || !connectionLost(store, now)) return null;
  return (
    <div class={store.offline ? "connection-banner is-offline" : "connection-banner"} data-testid="connection-banner">
      {store.offline ? <OfflineIcon /> : <ReconnectingIcon />}
      <span class="lines"><strong>{store.offline ? W.offline : W.reconnecting}</strong><small>{W.lastUpdate(clockAt(store.lastOk, now))}</small></span>
    </div>
  );
}

/** Stays mounted on every screen with one fixed word, so an outage is read out once and not again on each return to the to-dos. */
export function ConnectionStatus() {
  const { store, now } = useApp();
  return <div class="visually-hidden connection-status" aria-live="polite" data-testid="connection-status">{connectionLost(store, now) ? W.offline : ""}</div>;
}
