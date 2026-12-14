// `Tools` over the browser host's tool API: each method is one `POST <host>/v1/runs/<id>/call`, so the scripted
// reference solutions prove the host's tools. The host answers 422 with the tool's error text, which is thrown here.
// Persistent profiles and approvals are not served by the host. The desktop and hand-offs are: the desktop calls map
// to the `desktop_*` actions and `handOff` to `hand_off`.

import type * as files from "../reference/files.ts";
import type * as http from "../reference/http.ts";
import type * as signin from "../reference/signin.ts";
import type * as visual from "../reference/visual.ts";
import type { Element, SnapshotOptions, TabInfo, Tools } from "../tools.ts";
import type * as desktop from "../reference/desktop.ts";
import type * as handoff from "../reference/handoff.ts";

interface HostResult {
  kind: "snapshot" | "diff" | "result";
  text: string;
  value?: unknown;
  image?: { mime: "image/png"; data: string; width: number; height: number };
}

const target = (element: Element) => ("ref" in element ? { ref: element.ref } : { role: element.role, name: element.name });
const unsupported = (name: string) => Promise.reject(new Error(`the browser host has no ${name} tool`));

export class HostTools implements Tools {
  readonly #host: string;
  readonly #id: string;

  constructor(host: string, id: string) {
    this.#host = host.replace(/\/+$/, "");
    this.#id = id;
  }

  async #call(call: Record<string, unknown>): Promise<HostResult> {
    const response = await fetch(`${this.#host}/v1/runs/${encodeURIComponent(this.#id)}/call`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(call),
    });
    const body = (await response.json()) as HostResult & { error?: string };
    if (response.status === 422) throw new Error(body.error);
    if (!response.ok) throw new Error(`host answered ${response.status}: ${body.error ?? ""}`);
    return body;
  }

  async #text(call: Record<string, unknown>): Promise<string> {
    return (await this.#call(call)).text;
  }

  open(url: string, options: { background?: boolean } = {}) {
    return this.#text({ action: "open", url, background: options.background });
  }
  goto(url: string) {
    return this.#text({ action: "goto", url });
  }
  async tabs() {
    return (await this.#call({ action: "tabs" })).value as TabInfo[];
  }
  use(tab: string) {
    return this.#text({ action: "use", tab });
  }
  close(tab: string) {
    return this.#text({ action: "close", tab });
  }
  keep(tab: string) {
    return this.#text({ action: "keep", tab });
  }

  /** A named, empty, non-persistent profile of the run. Persistent profiles are not served by the host. */
  profile(name: string, options: { persistent?: boolean } = {}) {
    if (options.persistent) return unsupported("persistent profile");
    return this.#text({ action: "profile", name });
  }
  closeProfile() {
    return unsupported("closeProfile");
  }

  snapshot(options: SnapshotOptions = {}) {
    return this.#text({ action: "snapshot", tab: options.tab, scope: options.scope, interactive: options.interactive, diff: options.diff });
  }
  readText(ref: string) {
    return this.#text({ action: "read_text", ref });
  }
  waitForText(value: string, timeoutMs?: number) {
    return this.#text({ action: "wait_for_text", text: value, timeout_ms: timeoutMs });
  }

  click(element: Element) {
    return this.#text({ action: "click", ...target(element) });
  }
  fill(element: Element, value: string) {
    return this.#text({ action: "fill", value, ...target(element) });
  }
  select(element: Element, value: string) {
    return this.#text({ action: "select", value, ...target(element) });
  }
  press(key: string, element?: Element) {
    return this.#text({ action: "press", key, ...(element ? target(element) : {}) });
  }
  upload(element: Element, names: string[]) {
    return this.#text({ action: "upload", files: names, ...target(element) });
  }

  async screenshot(options: visual.ScreenshotOptions = {}): Promise<visual.Screenshot> {
    const result = await this.#call({ action: "screenshot", ref: options.ref, full_page: options.fullPage, annotate: options.annotate, save: options.save });
    if (!result.image) throw new Error("the host returned no image");
    const value = result.value as { legend: visual.Screenshot["legend"]; saved?: string };
    return { png: Buffer.from(result.image.data, "base64"), width: result.image.width, height: result.image.height, legend: value.legend, saved: value.saved };
  }
  clickAt(x: number, y: number) {
    return this.#text({ action: "click_at", x, y });
  }
  async downloads() {
    return (await this.#call({ action: "downloads" })).value as files.Download[];
  }
  async request(options: http.RequestOptions) {
    return (await this.#call({ action: "request", url: options.url, method: options.method, body: options.body })).value as http.Response;
  }

  /** The host reads the vault item and fills the form itself; the password never travels through here. */
  signIn(options: signin.SignInOptions) {
    return this.#text({ action: "sign_in", item: options.item });
  }
  async handOff(reason: string): Promise<handoff.HandoffResult> {
    const { returned, url } = (await this.#call({ action: "hand_off", reason })).value as handoff.HandoffResult;
    return { returned, url };
  }
  approve(): Promise<boolean> {
    return unsupported("approve");
  }
  async desktop<K extends keyof desktop.Calls>(call: K, args: desktop.Calls[K]["args"]): Promise<desktop.Calls[K]["result"]> {
    const a = args as Record<string, string | number>;
    switch (call) {
      case "tree":
        return (await this.#call({ action: "desktop_tree" })).value as desktop.Calls[K]["result"];
      case "doAction":
        await this.#call({ action: "desktop_do", node: a.nodeId, do: a.action });
        break;
      case "setText":
        await this.#call({ action: "desktop_set_text", node: a.nodeId, text: a.text });
        break;
      case "focus":
        await this.#call({ action: "desktop_focus", window: a.windowId });
        break;
      case "key":
        await this.#call({ action: "desktop_key", key: a.combo });
        break;
      case "type":
        await this.#call({ action: "desktop_type", text: a.text });
        break;
      case "click":
        await this.#call({ action: "desktop_click", x: a.x, y: a.y });
        break;
    }
    return null as desktop.Calls[K]["result"];
  }
}
