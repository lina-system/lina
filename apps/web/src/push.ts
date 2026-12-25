import type { PushSubscriptionRequest, SeenRequest } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import type { Source } from "../../client/src/data/source";
import { readToken } from "../../client/src/data/token";
import { isStandalone } from "./standalone";
import { W } from "../../client/src/words";

export interface PushSubscriptionLike { readonly endpoint: string; toJSON(): PushSubscriptionJSON; unsubscribe(): Promise<boolean>; }
export interface PushManagerLike { getSubscription(): Promise<PushSubscriptionLike | null>; subscribe(options: { userVisibleOnly: true; applicationServerKey: Uint8Array<ArrayBuffer> }): Promise<PushSubscriptionLike>; }
export interface CloseMatch { readonly tags?: readonly string[]; readonly prefixes?: readonly string[]; }
export interface OpenRequest { readonly kind: string; readonly target: string; readonly hash: string; readonly tag: string; }

export interface PushHost {
  readonly ios: boolean; standalone(): boolean; permission(): NotificationPermission | null; requestPermission(): Promise<NotificationPermission>;
  manager(): Promise<PushManagerLike | null>; close(match: CloseMatch): void; onOpen(listener: (open: OpenRequest) => void): () => void;
  /** Puts the number on the installed app's icon, or takes it away at zero; null where the browser has no app badge. */
  readonly badge: ((count: number) => void) | null;
}

type Host = Pick<Window, "matchMedia"> & { navigator: Navigator & { standalone?: boolean }; Notification?: typeof Notification; PushManager?: unknown };
const onIos = (nav: Navigator) => /iPad|iPhone|iPod/.test(nav.userAgent) || (nav.platform === "MacIntel" && nav.maxTouchPoints > 1);

export function browserPushHost(host: Host = window as unknown as Host, manager?: PushManagerLike): PushHost {
  const worker = host.navigator.serviceWorker as ServiceWorkerContainer | undefined, production = import.meta.env.PROD;
  return {
    ios: onIos(host.navigator), standalone: () => isStandalone(host),
    permission: () => (typeof host.Notification === "function" ? host.Notification.permission : null),
    requestPermission: () => (host.Notification ? host.Notification.requestPermission() : Promise.resolve("denied")),
    manager: async () => (!worker || !("PushManager" in host) ? null : manager ?? (production ? (await worker.ready).pushManager : null)),
    close: (match) => { if (worker && production) void worker.ready.then((r) => r.active?.postMessage({ type: "lina-close", tags: [...(match.tags ?? [])], prefixes: [...(match.prefixes ?? [])] })); },
    onOpen: (listener) => {
      if (!worker) return () => {};
      const receive = (e: MessageEvent) => { const d = e.data as { type?: unknown } & Partial<OpenRequest>; if (d?.type === "lina-open" && typeof d.hash === "string") listener({ kind: String(d.kind ?? ""), target: String(d.target ?? ""), hash: d.hash, tag: String(d.tag ?? "") }); };
      worker.addEventListener("message", receive);
      return () => worker.removeEventListener("message", receive);
    },
    badge: "setAppBadge" in host.navigator ? (count) => { (count > 0 ? host.navigator.setAppBadge(count) : host.navigator.clearAppBadge()).catch((error: unknown) => console.warn("push: the app badge was refused", error)); } : null,
  };
}

export const base64UrlBytes = (text: string): Uint8Array<ArrayBuffer> =>
  Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(text.length / 4) * 4, "=")), (c) => c.charCodeAt(0));

export function subscriptionBody(subscription: PushSubscriptionLike): PushSubscriptionRequest | null {
  const json = subscription.toJSON(), p256dh = json.keys?.p256dh, auth = json.keys?.auth;
  return !json.endpoint || !p256dh || !auth ? null : { endpoint: json.endpoint, expirationTime: json.expirationTime ?? null, keys: { p256dh, auth } };
}

/** The windows of a browser share its subscription and its icon: a page may change them for its own sign-in, or when nobody is signed in. */
const mayChange = (source: Source) => !(source instanceof HttpSource) || source.current || readToken() === null;

export type PushState = "loading" | "unknown" | "off" | "home" | "unsupported" | "blocked" | "ready" | "on";

export class Push {
  state: PushState = "loading"; busy = false; error: string | null = null;
  private key: string | null = null; private subscription: PushSubscriptionLike | null = null;
  private signOuts = 0;
  constructor(private readonly source: Source, private readonly host: PushHost, private readonly onChange: () => void) {}
  private set(state: PushState, error: string | null = null): void { this.state = state; this.error = error; this.busy = false; this.onChange(); }

  /**
   * The core took the subscription. For one it did not know it has new ids (lina#2146), so no later push names what an
   * earlier subscription showed here: those notifications are closed now.
   */
  private kept(subscription: PushSubscriptionLike, created: boolean): void {
    if (created) this.host.close({ prefixes: [""] });
    this.subscription = subscription;
    this.set("on");
  }

  /** The device was forgotten: it gets no more notifications. The next sign-in reads the state again. */
  signedOut(): void {
    this.signOuts += 1; this.subscription = null; this.set("unknown");
    void this.host.manager().then((manager) => manager?.getSubscription()).then(async (held) => { if (held && readToken() === null) await held.unsubscribe(); })
      .catch((error: unknown) => console.warn("push: the subscription of the forgotten device was not ended", error));
  }

  async start(): Promise<void> {
    const signOuts = this.signOuts;
    if (this.host.ios && !this.host.standalone()) return this.set("home");
    const key = await this.source.pushKey();
    if (key.kind === "missing") return this.set("off");
    if (key.kind !== "data") return this.set("unknown");
    if (!key.data.enabled || !key.data.publicKey) return this.set("off");
    this.key = key.data.publicKey;
    const manager = await this.host.manager(), permission = this.host.permission();
    if (!manager || permission === null) return this.set("unsupported");
    if (permission === "denied") return this.set("blocked");
    const current = permission === "granted" ? await manager.getSubscription() : null, body = current ? subscriptionBody(current) : null;
    if (!current || !body) return this.set("ready");
    const saved = await this.source.savePushSubscription(body);
    if (signOuts !== this.signOuts) return;
    if (!saved.ok && saved.status === 503) return this.set("off");
    this.kept(current, saved.ok && saved.data.created);
  }

  async turnOn(): Promise<void> {
    if (this.busy || this.state !== "ready" || !this.key) return;
    const signOuts = this.signOuts;
    this.set("ready"); this.busy = true; this.onChange();
    let permission = this.host.permission();
    if (permission === "default") permission = await this.host.requestPermission();
    if (permission === "denied") return this.set("blocked");
    if (permission !== "granted") return this.set("ready");
    const manager = await this.host.manager();
    if (!manager) return this.set("unsupported");
    let subscription: PushSubscriptionLike;
    try { subscription = await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(this.key) }); }
    catch (error) { console.warn("push: subscribe failed", error); return this.set("ready", W.pushOnFailed); }
    const body = subscriptionBody(subscription), saved = body ? await this.source.savePushSubscription(body) : null;
    if (saved?.ok && signOuts === this.signOuts) return this.kept(subscription, saved.data.created);
    if (mayChange(this.source)) await subscription.unsubscribe();
    if (signOuts !== this.signOuts) return;
    if (saved && !saved.ok && saved.status === 503) this.set("off"); else this.set("ready", W.pushOnFailed);
  }

  async turnOff(): Promise<void> {
    const subscription = this.subscription;
    if (this.busy || this.state !== "on" || !subscription) return;
    const signOuts = this.signOuts;
    this.busy = true; this.error = null; this.onChange();
    const removed = await this.source.removePushSubscription({ endpoint: subscription.endpoint });
    if (signOuts !== this.signOuts) return;
    if (!removed.ok) return this.set("on", W.pushOffFailed);
    if (mayChange(this.source)) await subscription.unsubscribe();
    this.subscription = null; this.set("ready");
  }
}

/** The app's side of the core's delivery record (lina#177): the number on its icon, and the items the person opened. */
export class Outgoing {
  private reading = false; private stale = false; private clears = 0;
  private readonly shown = new Set<SeenRequest>(); private readonly refused = new Set<SeenRequest>();
  constructor(private readonly source: Source, private readonly host: PushHost) {}

  /** The data or the core's record changed, or the stream connected: refused seen calls go again, and the number is read. */
  update(): Promise<void> {
    for (const item of [...this.refused]) void this.seen(item);
    return this.refresh();
  }

  /** The windows of a device share its icon, so one whose token is gone or replaced has no number to show there. */
  private signedIn = () => !(this.source instanceof HttpSource) || this.source.current;

  /** Signed out: no number, whatever a read still under way answers. The number of a sign-in stored since stays. */
  clear(): void { this.clears += 1; this.stale = false; if (mayChange(this.source)) this.host.badge?.(0); }

  /** One read at a time: a change during a read is read once more after it, so the last number shown is the newest. */
  private async refresh(): Promise<void> {
    if (!this.host.badge) return;
    this.stale = true;
    if (this.reading) return;
    this.reading = true;
    while (this.stale) {
      this.stale = false;
      const clears = this.clears, read = await this.source.outgoingBadge();
      if (read.kind === "data" && clears === this.clears && this.signedIn()) this.host.badge(read.data.count);
    }
    this.reading = false;
  }

  /**
   * An item is on the screen until the returned function runs. A refused call is kept only that long: sent later, it
   * could drop a newer row the person has not seen.
   */
  opened(item: SeenRequest): () => void {
    this.shown.add(item);
    void this.seen(item);
    return () => { this.shown.delete(item); this.refused.delete(item); };
  }

  private async seen(item: SeenRequest): Promise<void> {
    this.refused.delete(item);
    const marked = await this.source.markOutgoingSeen(item);
    if (marked.ok) return this.refresh();
    console.warn("outgoing: an opened item was not marked seen", item.item_kind, marked.status, marked.detail);
    if (this.shown.has(item)) this.refused.add(item);
  }
}
