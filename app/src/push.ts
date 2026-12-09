import type { Notice, PushSubscriptionRequest } from "./api/client";
import type { Source } from "./data/source";
import { noticeLine } from "./model/notice";
import { isStandalone } from "./swipe-back";
import { W } from "./words";

export interface PushSubscriptionLike {
  readonly endpoint: string;
  toJSON(): PushSubscriptionJSON;
  unsubscribe(): Promise<boolean>;
}

export interface PushManagerLike {
  getSubscription(): Promise<PushSubscriptionLike | null>;
  subscribe(options: { userVisibleOnly: true; applicationServerKey: Uint8Array<ArrayBuffer> }): Promise<PushSubscriptionLike>;
}

export interface CloseMatch {
  readonly tags?: readonly string[];
  readonly prefixes?: readonly string[];
}

export function noticeTag(notice: Notice): string {
  return `notice:${notice.item_id ?? ""}:${notice.id}`;
}

export interface Shown {
  readonly tag: string;
  readonly body: string;
  readonly kind: string;
  readonly target: string;
}

export interface OpenRequest {
  readonly kind: string;
  readonly target: string;
  readonly hash: string;

  readonly tag: string;
}

export interface PushHost {

  readonly ios: boolean;
  standalone(): boolean;

  permission(): NotificationPermission | null;
  requestPermission(): Promise<NotificationPermission>;

  manager(): Promise<PushManagerLike | null>;

  close(match: CloseMatch): void;

  show(shown: Shown): void;
  onOpen(listener: (open: OpenRequest) => void): () => void;
}

type Host = Pick<Window, "matchMedia"> & { navigator: Navigator & { standalone?: boolean }; Notification?: typeof Notification; PushManager?: unknown };

function onIos(navigator: Navigator): boolean {

  return /iPad|iPhone|iPod/.test(navigator.userAgent) || (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1);
}

export function browserPushHost(host: Host = window as unknown as Host, manager?: PushManagerLike): PushHost {
  const worker = host.navigator.serviceWorker as ServiceWorkerContainer | undefined;
  const production = import.meta.env.PROD;
  return {
    ios: onIos(host.navigator),
    standalone: () => isStandalone(host),
    permission: () => (typeof host.Notification === "function" ? host.Notification.permission : null),
    requestPermission: () => (host.Notification ? host.Notification.requestPermission() : Promise.resolve("denied")),
    async manager() {
      if (!worker || !("PushManager" in host)) return null;
      if (manager) return manager;
      return production ? (await worker.ready).pushManager : null;
    },
    close(match) {
      if (!worker || !production) return;
      void worker.ready.then((registration) => registration.active?.postMessage({ type: "lina-close", tags: [...(match.tags ?? [])], prefixes: [...(match.prefixes ?? [])] }));
    },
    show({ tag, body, kind, target }) {
      if (!worker || !production) return;
      void worker.ready.then((registration) =>
        registration.showNotification("LINA", { tag, body, lang: "ko", icon: new URL("icons/icon-192.png", registration.scope).href, data: { kind, target } }),
      );
    },
    onOpen(listener) {
      if (!worker) return () => {};
      const receive = (event: MessageEvent) => {
        const data = event.data as { type?: unknown } & Partial<OpenRequest>;
        if (data?.type === "lina-open" && typeof data.hash === "string") {
          listener({ kind: String(data.kind ?? ""), target: String(data.target ?? ""), hash: data.hash, tag: String(data.tag ?? "") });
        }
      };
      worker.addEventListener("message", receive);
      return () => worker.removeEventListener("message", receive);
    },
  };
}

export function base64UrlBytes(text: string): Uint8Array<ArrayBuffer> {
  const binary = atob(text.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(text.length / 4) * 4, "="));
  return Uint8Array.from(binary, (char) => char.charCodeAt(0));
}

export function subscriptionBody(subscription: PushSubscriptionLike): PushSubscriptionRequest | null {
  const json = subscription.toJSON();
  const p256dh = json.keys?.p256dh;
  const auth = json.keys?.auth;
  if (!json.endpoint || !p256dh || !auth) return null;
  return { endpoint: json.endpoint, expirationTime: json.expirationTime ?? null, keys: { p256dh, auth } };
}

export type PushState = "loading" | "unknown" | "off" | "home" | "unsupported" | "blocked" | "ready" | "on";

export class Push {
  state: PushState = "loading";
  busy = false;
  error: string | null = null;
  private key: string | null = null;
  private subscription: PushSubscriptionLike | null = null;

  private told: Set<string> | null = null;

  constructor(
    private readonly source: Source,
    private readonly host: PushHost,
    private readonly onChange: () => void,
  ) {}

  private set(state: PushState, error: string | null = null): void {
    this.state = state;
    this.error = error;
    this.busy = false;
    this.onChange();
  }

  async start(): Promise<void> {
    if (this.host.ios && !this.host.standalone()) return this.set("home");
    const key = await this.source.pushKey();
    if (key.kind === "missing") return this.set("off");
    if (key.kind !== "data") return this.set("unknown");
    if (!key.data.enabled || !key.data.publicKey) return this.set("off");
    this.key = key.data.publicKey;
    const manager = await this.host.manager();
    const permission = this.host.permission();
    if (!manager || permission === null) return this.set("unsupported");
    if (permission === "denied") return this.set("blocked");
    const current = permission === "granted" ? await manager.getSubscription() : null;
    const body = current ? subscriptionBody(current) : null;
    if (!current || !body) return this.set("ready");
    const saved = await this.source.savePushSubscription(body);
    if (!saved.ok && saved.status === 503) return this.set("off");

    this.subscription = current;
    this.set("on");
  }

  async turnOn(): Promise<void> {
    if (this.busy || this.state !== "ready" || !this.key) return;
    this.set("ready");
    this.busy = true;
    this.onChange();
    let permission = this.host.permission();
    if (permission === "default") permission = await this.host.requestPermission();
    if (permission === "denied") return this.set("blocked");
    if (permission !== "granted") return this.set("ready");
    const manager = await this.host.manager();
    if (!manager) return this.set("unsupported");
    let subscription: PushSubscriptionLike;
    try {
      subscription = await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(this.key) });
    } catch (error) {
      console.warn("push: subscribe failed", error);
      return this.set("ready", W.pushOnFailed);
    }
    const body = subscriptionBody(subscription);
    const saved = body ? await this.source.savePushSubscription(body) : null;
    if (!saved?.ok) {
      await subscription.unsubscribe();
      return saved?.status === 503 ? this.set("off") : this.set("ready", W.pushOnFailed);
    }
    this.subscription = subscription;
    this.set("on");
  }

  tell(notices: readonly Notice[] | undefined): void {
    if (!notices) return;
    const told = this.told;
    this.told = new Set(notices.map((notice) => notice.id));
    if (!told || this.state !== "on") return;
    for (const notice of notices) {
      if (!notice.read && !told.has(notice.id)) this.host.show({ tag: noticeTag(notice), body: noticeLine(notice), kind: "notice", target: notice.item_id ?? "" });
    }
  }

  async turnOff(): Promise<void> {
    const subscription = this.subscription;
    if (this.busy || this.state !== "on" || !subscription) return;
    this.busy = true;
    this.error = null;
    this.onChange();
    const removed = await this.source.removePushSubscription({ endpoint: subscription.endpoint });
    if (!removed.ok) return this.set("on", W.pushOffFailed);
    await subscription.unsubscribe();
    this.subscription = null;
    this.set("ready");
  }
}
