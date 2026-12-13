// `Tools` over the browser host's tool API: each method is one `POST <host>/v1/runs/<id>/call`, so the scripted
// reference solutions prove the host's tools. The host answers 422 with the tool's error text, which is thrown here.
// Profiles, hand-offs, approvals and the desktop are not served by the host; `signIn` is composed here from the
// vault of the mock services and the host's own fill and click tools.

import type { Start } from "../model.ts";
import { refOf } from "../reference/tools.ts";
import type * as files from "../reference/files.ts";
import type * as http from "../reference/http.ts";
import type * as signin from "../reference/signin.ts";
import type * as visual from "../reference/visual.ts";
import { control } from "../reference/control.ts";
import type { Element, SnapshotOptions, TabInfo, Tools } from "../tools.ts";
import type * as handoff from "../reference/handoff.ts";
import type { VaultItem } from "../model.ts";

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
  readonly #start: Start;

  constructor(host: string, id: string, start: Start) {
    this.#host = host.replace(/\/+$/, "");
    this.#id = id;
    this.#start = start;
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

  /** The host has one profile per run. A name other than a persistent one selects it, so a task that wants an
   * empty profile gets the run's fresh one. */
  async profile(name: string, options: { persistent?: boolean } = {}) {
    if (options.persistent) return unsupported("persistent profile");
    return `profile ${name}`;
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

  /** Signs in by filling the form of the active tab from a vault item, with the host's own tools. The password
   * travels in the fill call only: no host result echoes a filled value. */
  async signIn(options: signin.SignInOptions): Promise<string> {
    const item = await control<VaultItem>(this.#start, "GET", `/vault/${encodeURIComponent(options.item)}`);
    if (item.totp) return unsupported("one-time code");
    const form = await this.snapshot({ interactive: true });
    await this.fill({ ref: refOf(form, /textbox "(User|E-?mail|Username)/i) }, item.username);
    const password = refOf(form, /textbox "Password"/);
    await this.fill({ ref: password }, item.password);
    await this.press("Enter", { ref: password });
    for (let attempt = 0; attempt < 40; attempt++) {
      if (!/textbox "Password"/.test(await this.snapshot({ interactive: true }))) return `signed in as ${item.username}`;
      await new Promise((resolve) => setTimeout(resolve, 200));
    }
    throw new Error("the sign-in form is still shown: the credentials were not accepted");
  }
  handOff(): Promise<handoff.HandoffResult> {
    return unsupported("handOff");
  }
  approve(): Promise<boolean> {
    return unsupported("approve");
  }
  desktop(): never {
    throw new Error("the browser host has no desktop tool");
  }
}
