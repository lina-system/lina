import type { Notice, PushSubscriptionRequest } from "../../client/src/api/client";
import type { Source } from "../../client/src/data/source";
import { noticeLine } from "../../client/src/model/notice";
import { href } from "./router";
import { isStandalone } from "./standalone";
import { LANGUAGE } from "../../client/src/language";
import { W } from "../../client/src/words";

export interface PushSubscriptionLike { readonly endpoint: string; toJSON(): PushSubscriptionJSON; unsubscribe(): Promise<boolean>; }
export interface PushManagerLike { getSubscription(): Promise<PushSubscriptionLike | null>; subscribe(options: { userVisibleOnly: true; applicationServerKey: Uint8Array<ArrayBuffer> }): Promise<PushSubscriptionLike>; }
export interface CloseMatch { readonly tags?: readonly string[]; readonly prefixes?: readonly string[]; }
export const noticeTag = (notice: Notice) => `notice:${notice.item_id ?? ""}:${notice.id}`;
export interface Shown { readonly tag: string; readonly body: string; readonly kind: string; readonly target: string; readonly navigate: string; }
export interface OpenRequest { readonly kind: string; readonly target: string; readonly hash: string; readonly tag: string; }

export interface PushHost {
  readonly ios: boolean; standalone(): boolean; permission(): NotificationPermission | null; requestPermission(): Promise<NotificationPermission>;
  manager(): Promise<PushManagerLike | null>; close(match: CloseMatch): void; show(shown: Shown): void; onOpen(listener: (open: OpenRequest) => void): () => void;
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
    // `navigate` (Declarative Web Push's notification option) opens the address where the browser does it itself.
    show: ({ tag, body, kind, target, navigate }) => {
      if (worker && production) void worker.ready.then((r) => { const address = new URL(navigate, r.scope).href; return r.showNotification("LINA", { tag, body, lang: LANGUAGE, icon: new URL("icons/icon-192.png", r.scope).href, navigate: address, data: { kind, target, navigate: address } } as NotificationOptions); });
    },
    onOpen: (listener) => {
      if (!worker) return () => {};
      const receive = (e: MessageEvent) => { const d = e.data as { type?: unknown } & Partial<OpenRequest>; if (d?.type === "lina-open" && typeof d.hash === "string") listener({ kind: String(d.kind ?? ""), target: String(d.target ?? ""), hash: d.hash, tag: String(d.tag ?? "") }); };
      worker.addEventListener("message", receive);
      return () => worker.removeEventListener("message", receive);
    },
  };
}

export const base64UrlBytes = (text: string): Uint8Array<ArrayBuffer> =>
  Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(text.length / 4) * 4, "=")), (c) => c.charCodeAt(0));

export function subscriptionBody(subscription: PushSubscriptionLike): PushSubscriptionRequest | null {
  const json = subscription.toJSON(), p256dh = json.keys?.p256dh, auth = json.keys?.auth;
  return !json.endpoint || !p256dh || !auth ? null : { endpoint: json.endpoint, expirationTime: json.expirationTime ?? null, keys: { p256dh, auth } };
}

export type PushState = "loading" | "unknown" | "off" | "home" | "unsupported" | "blocked" | "ready" | "on";

export class Push {
  state: PushState = "loading"; busy = false; error: string | null = null;
  private key: string | null = null; private subscription: PushSubscriptionLike | null = null; private told: Set<string> | null = null;
  constructor(private readonly source: Source, private readonly host: PushHost, private readonly onChange: () => void) {}
  private set(state: PushState, error: string | null = null): void { this.state = state; this.error = error; this.busy = false; this.onChange(); }

  async start(): Promise<void> {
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
    if (!saved.ok && saved.status === 503) return this.set("off");
    this.subscription = current;
    this.set("on");
  }

  async turnOn(): Promise<void> {
    if (this.busy || this.state !== "ready" || !this.key) return;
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
    if (!saved?.ok) { await subscription.unsubscribe(); return saved?.status === 503 ? this.set("off") : this.set("ready", W.pushOnFailed); }
    this.subscription = subscription; this.set("on");
  }

  tell(notices: readonly Notice[] | undefined): void {
    if (!notices) return;
    const told = this.told;
    this.told = new Set(notices.map((n) => n.id));
    if (!told || this.state !== "on") return;
    for (const n of notices) if (!n.read && !told.has(n.id)) this.host.show({ tag: noticeTag(n), body: noticeLine(n), kind: "notice", target: n.item_id ?? "", navigate: href(n.item_id ? { name: "talks", card: n.item_id } : { name: "todos", first: true }) });
  }

  async turnOff(): Promise<void> {
    const subscription = this.subscription;
    if (this.busy || this.state !== "on" || !subscription) return;
    this.busy = true; this.error = null; this.onChange();
    const removed = await this.source.removePushSubscription({ endpoint: subscription.endpoint });
    if (!removed.ok) return this.set("on", W.pushOffFailed);
    await subscription.unsubscribe();
    this.subscription = null; this.set("ready");
  }
}
