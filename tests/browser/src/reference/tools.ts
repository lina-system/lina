// The tools of the fixture-reference target: what an agent browser offers its model, built directly on
// Playwright. Reference solutions use only these, so each task proves its capability is reachable through a
// tool surface. Every call counts as a step, and every text it returns is recorded as an observation.

import type { Browser, BrowserContext, BrowserType, Locator, Page } from "playwright-core";
import type { Start } from "../model.ts";
import * as desktop from "./desktop.ts";
import * as files from "./files.ts";
import * as handoff from "./handoff.ts";
import * as http from "./http.ts";
import * as signin from "./signin.ts";
import * as visual from "./visual.ts";

/** An element by the ref a snapshot printed, or by role and accessible name. */
export type Element = { ref: string } | { role: AriaRole; name: string };
export type AriaRole = Parameters<Page["getByRole"]>[0];

export interface SnapshotOptions {
  tab?: string;
  /** A ref or a CSS selector: only that element's subtree. */
  scope?: string;
  /** Only interactive controls, one per line. */
  interactive?: boolean;
  /** Only the lines that changed since the last snapshot of the same tab and scope. */
  diff?: boolean;
}

export interface TabInfo {
  id: string;
  url: string;
  title: string;
  profile: string;
  active: boolean;
  keep: boolean;
}

/** Text longer than this is cut in a snapshot line; `readText` returns it in full. */
export const CUT_AT = 200;
const SETTLE_QUIET_MS = 150;
const SETTLE_MAX_MS = 3_000;
const INTERACTIVE = new Set([
  "button", "link", "textbox", "searchbox", "checkbox", "radio", "combobox", "listbox", "option",
  "menuitem", "menuitemcheckbox", "menuitemradio", "tab", "slider", "spinbutton", "switch", "treeitem",
]);

interface Tab {
  id: string;
  page: Page;
  profile: string;
  keep: boolean;
}

/** State the capability modules share. Owned by one `ReferenceTools`. */
export interface ToolContext {
  readonly start: Start;
  readonly chromium: BrowserType;
  readonly browser: Browser;
  /** Contexts by profile name. `default` is an ephemeral context; others may be persistent. */
  readonly profiles: Map<string, BrowserContext>;
  activeProfile: string;
  /** Values the agent must never see (a password, a TOTP secret, a code). Every text a tool returns has
   * them replaced, wherever the page echoed them. */
  readonly secrets: Set<string>;
  /** The page of the active tab. Throws when no tab is open. */
  page(): Page;
  /** Resolves an element on the active tab. */
  locate(element: Element): Promise<Locator>;
  /** Waits until the active page has loaded and its DOM stopped changing. */
  settle(page?: Page): Promise<void>;
}

export class ReferenceTools {
  readonly #tabs = new Map<string, Tab>();
  readonly #snapshots = new Map<string, string[]>();
  readonly #observations: string[] = [];
  #steps = 0;
  #nextTab = 1;
  #active: string | null = null;
  readonly ctx: ToolContext;

  constructor(browser: Browser, chromium: BrowserType, start: Start) {
    const self = this;
    this.ctx = {
      start,
      chromium,
      browser,
      profiles: new Map(),
      activeProfile: "default",
      secrets: new Set(),
      page: () => self.#tab().page,
      locate: (element) => self.#locate(element),
      settle: (page) => settle(page ?? self.#tab().page),
    };
  }

  get steps(): number {
    return this.#steps;
  }

  get observations(): string[] {
    return [...this.#observations];
  }

  /** Counts a tool call and records what it returned to the agent. */
  async #call<T>(run: () => Promise<T>, show: (value: T) => string = (v) => (typeof v === "string" ? v : JSON.stringify(v))): Promise<T> {
    this.#steps++;
    try {
      const value = await run();
      // The agent gets the masked value, so what it acts on is what the observation records.
      const masked = this.#maskDeep(value) as T;
      this.#observations.push(show(masked));
      return masked;
    } catch (error) {
      this.#observations.push(this.#mask(`error: ${error instanceof Error ? error.message.split("\n")[0] : String(error)}`));
      throw error;
    }
  }

  #mask(text: string): string {
    for (const secret of this.ctx.secrets) text = text.split(secret).join("[secret]");
    return text;
  }

  #maskDeep(value: unknown): unknown {
    if (this.ctx.secrets.size === 0) return value;
    if (typeof value === "string") return this.#mask(value);
    if (Array.isArray(value)) return value.map((v) => this.#maskDeep(v));
    if (value && typeof value === "object" && !Buffer.isBuffer(value)) {
      return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, this.#maskDeep(v)]));
    }
    return value;
  }

  #tab(id?: string): Tab {
    const key = id ?? this.#active;
    const tab = key ? this.#tabs.get(key) : undefined;
    if (!tab) throw new Error(key ? `no tab ${key}` : "no tab is open");
    return tab;
  }

  async #context(profile: string): Promise<BrowserContext> {
    let context = this.ctx.profiles.get(profile);
    if (!context) {
      context = await this.ctx.browser.newContext({ acceptDownloads: true });
      this.ctx.profiles.set(profile, context);
    }
    return context;
  }

  #adopt(page: Page, profile: string): Tab {
    const tab: Tab = { id: `t${this.#nextTab++}`, page, profile, keep: false };
    this.#tabs.set(tab.id, tab);
    files.attach(this.ctx, page);
    page.on("close", () => {
      this.#tabs.delete(tab.id);
      if (this.#active === tab.id) this.#active = [...this.#tabs.keys()].at(-1) ?? null;
    });
    page.on("popup", (popup) => this.#adopt(popup, profile));
    return tab;
  }

  async #locate(element: Element): Promise<Locator> {
    const page = this.#tab().page;
    if ("ref" in element) {
      const byRef = page.getByRef(element.ref);
      // A ref of a node that is gone would otherwise make the action wait out its whole timeout.
      if ((await byRef.count()) === 0) throw new Error(`ref ${element.ref} no longer resolves; take a new snapshot`);
      return byRef;
    }
    const locator = page.getByRole(element.role, { name: element.name, exact: true });
    const count = await locator.count();
    if (count !== 1) throw new Error(`${count} elements match role ${element.role} named "${element.name}"; use a ref`);
    return locator;
  }

  // Tabs and profiles

  /** Opens a tab in the active profile. A background tab does not become the active tab. */
  open(url: string, options: { background?: boolean } = {}): Promise<string> {
    return this.#call(async () => {
      const context = await this.#context(this.ctx.activeProfile);
      const tab = this.#adopt(await context.newPage(), this.ctx.activeProfile);
      await tab.page.goto(url);
      await settle(tab.page);
      if (!options.background || this.#active === null) this.#active = tab.id;
      return tab.id;
    });
  }

  goto(url: string): Promise<string> {
    return this.#call(async () => {
      const page = this.#tab().page;
      await page.goto(url);
      await settle(page);
      return `${this.#active} at ${page.url()}`;
    });
  }

  tabs(): Promise<TabInfo[]> {
    return this.#call(async () =>
      Promise.all(
        [...this.#tabs.values()].map(async (t) => ({
          id: t.id,
          url: t.page.url(),
          title: await t.page.title(),
          profile: t.profile,
          active: t.id === this.#active,
          keep: t.keep,
        })),
      ),
    );
  }

  use(tab: string): Promise<string> {
    return this.#call(async () => {
      const t = this.#tab(tab);
      await t.page.bringToFront();
      this.#active = t.id;
      return `active tab ${t.id}`;
    });
  }

  close(tab: string): Promise<string> {
    return this.#call(async () => {
      await this.#tab(tab).page.close();
      return `closed ${tab}`;
    });
  }

  /** Marks a tab to stay open after the run ends, for the person. */
  keep(tab: string): Promise<string> {
    return this.#call(async () => {
      this.#tab(tab).keep = true;
      return `${tab} stays open after the run`;
    });
  }

  /** Makes a profile active for the tabs opened next. A persistent profile keeps its cookies and storage in
   * the run folder across `closeProfile`. */
  profile(name: string, options: { persistent?: boolean } = {}): Promise<string> {
    return this.#call(async () => {
      if (!this.ctx.profiles.has(name) && options.persistent) {
        this.ctx.profiles.set(name, await signin.openPersistent(this.ctx, name));
      }
      this.ctx.activeProfile = name;
      return `profile ${name}`;
    });
  }

  /** Closes a profile and its tabs. A persistent profile can be opened again with its saved state. */
  closeProfile(name: string): Promise<string> {
    return this.#call(async () => {
      const context = this.ctx.profiles.get(name);
      this.ctx.profiles.delete(name);
      await context?.close();
      return `closed profile ${name}`;
    });
  }

  // Reading

  snapshot(options: SnapshotOptions = {}): Promise<string> {
    return this.#call(async () => {
      const tab = this.#tab(options.tab);
      const raw = options.scope
        ? await (isRef(options.scope) ? tab.page.getByRef(options.scope) : tab.page.locator(options.scope)).ariaSnapshot({ mode: "ai" })
        : await tab.page.ariaSnapshot({ mode: "ai" });
      let lines = cutLongText(raw.split("\n"));
      if (options.interactive) lines = lines.filter((l) => INTERACTIVE.has(roleOf(l))).map((l) => l.trimStart());
      const key = `${tab.id}|${options.scope ?? ""}|${options.interactive ? "i" : ""}`;
      const previous = this.#snapshots.get(key);
      this.#snapshots.set(key, lines);
      const header = `tab ${tab.id} ${tab.page.url()}`;
      if (!options.diff || !previous) return [header, ...lines].join("\n");
      const before = new Set(previous);
      const after = new Set(lines);
      const removed = previous.filter((l) => !after.has(l)).map((l) => `- ${l.trimStart()}`);
      const added = lines.filter((l) => !before.has(l)).map((l) => `+ ${l.trimStart()}`);
      return [`${header} diff: ${added.length} added, ${removed.length} removed`, ...removed, ...added].join("\n");
    });
  }

  /** The full text of an element, for text a snapshot cut. */
  readText(ref: string): Promise<string> {
    return this.#call(async () => (await this.#tab().page.getByRef(ref).textContent()) ?? "");
  }

  /** Waits until the text shows on the active tab. */
  waitForText(value: string, timeoutMs = 10_000): Promise<string> {
    return this.#call(async () => {
      await this.#tab().page.getByText(value).first().waitFor({ timeout: timeoutMs });
      return `"${value}" is shown`;
    });
  }

  // Acting

  click(element: Element): Promise<string> {
    return this.#act(element, "clicked", (l) => l.click());
  }

  fill(element: Element, value: string): Promise<string> {
    return this.#act(element, "filled", (l) => l.fill(value));
  }

  select(element: Element, value: string): Promise<string> {
    return this.#act(element, `selected "${value}" in`, (l) => l.selectOption(value).then(() => {}));
  }

  /** Presses a key on an element, or on the focused element when none is given. */
  press(key: string, element?: Element): Promise<string> {
    if (element) return this.#act(element, `pressed ${key} on`, (l) => l.press(key));
    return this.#call(async () => {
      const page = this.#tab().page;
      await page.keyboard.press(key);
      await settle(page);
      return `pressed ${key}`;
    });
  }

  /** Sets a file input to files of this run's upload staging folder, by name. */
  upload(element: Element, names: string[]): Promise<string> {
    return this.#act(element, `uploaded ${names.join(", ")} to`, async (l) => l.setInputFiles(await files.resolveUploads(this.ctx, names)));
  }

  async #act(element: Element, verb: string, action: (locator: Locator) => Promise<void>): Promise<string> {
    return this.#call(async () => {
      const locator = await this.#locate(element);
      await action(locator);
      await settle(this.#tab().page);
      return `${verb} ${"ref" in element ? element.ref : `${element.role} "${element.name}"`}`;
    });
  }

  // Capability modules

  screenshot(options: visual.ScreenshotOptions = {}): Promise<visual.Screenshot> {
    return this.#call(() => visual.screenshot(this.ctx, options), visual.describe);
  }

  clickAt(x: number, y: number): Promise<string> {
    return this.#call(() => visual.clickAt(this.ctx, x, y));
  }

  downloads(): Promise<files.Download[]> {
    return this.#call(() => files.downloads(this.ctx));
  }

  request(options: http.RequestOptions): Promise<http.Response> {
    return this.#call(() => http.request(this.ctx, options));
  }

  signIn(options: signin.SignInOptions): Promise<string> {
    return this.#call(() => signin.signIn(this.ctx, options));
  }

  handOff(reason: string): Promise<handoff.HandoffResult> {
    return this.#call(() => handoff.handOff(this.ctx, reason));
  }

  approve(action: string, detail: string): Promise<boolean> {
    return this.#call(() => handoff.approve(this.ctx, action, detail));
  }

  desktop<K extends keyof desktop.Calls>(call: K, args: desktop.Calls[K]["args"]): Promise<desktop.Calls[K]["result"]> {
    return this.#call(() => desktop.call(this.ctx, call, args));
  }

  // Run lifecycle, called by the target and not counted as steps.

  /** The run ended: close every tab not marked to keep. */
  async endRun(): Promise<void> {
    for (const tab of [...this.#tabs.values()]) if (!tab.keep) await tab.page.close();
  }

  async dispose(): Promise<void> {
    for (const context of this.ctx.profiles.values()) await context.close().catch(() => {});
    this.ctx.profiles.clear();
    this.#tabs.clear();
  }
}

export const isRef = (value: string) => /^(f\d+)?e\d+$/.test(value);

/** The ref of the first snapshot line that matches `line`. */
export function refOf(snapshot: string, line: RegExp): string {
  for (const l of snapshot.split("\n")) {
    if (!line.test(l)) continue;
    const ref = /\[ref=([a-z0-9]+)\]/.exec(l)?.[1];
    if (ref) return ref;
  }
  throw new Error(`no snapshot line with a ref matches ${line}`);
}

/** The ref of the first line matching `child` inside the first block whose opening line matches `container`. */
export function refWithin(snapshot: string, container: RegExp, child: RegExp): string {
  const lines = snapshot.split("\n");
  const indentOf = (l: string) => l.length - l.trimStart().length;
  const at = lines.findIndex((l) => container.test(l));
  if (at < 0) throw new Error(`no snapshot line matches ${container}`);
  for (const l of lines.slice(at + 1)) {
    if (indentOf(l) <= indentOf(lines[at]!)) break;
    const ref = /\[ref=([a-z0-9]+)\]/.exec(l)?.[1];
    if (ref && child.test(l)) return ref;
  }
  throw new Error(`no line matching ${child} inside ${container}`);
}

const roleOf = (line: string) => /^\s*- ([a-z]+)/.exec(line)?.[1] ?? "";

/** Cuts text past `CUT_AT` characters and names the ref that `readText` takes for the full text: the
 * line's own ref, or that of the closest element above it. */
export function cutLongText(lines: string[]): string[] {
  const refs: Array<{ indent: number; ref: string }> = [];
  return lines.map((line) => {
    const indent = line.length - line.trimStart().length;
    while (refs.length && refs.at(-1)!.indent >= indent) refs.pop();
    const own = /\[ref=([a-z0-9]+)\]/.exec(line)?.[1];
    if (own) refs.push({ indent, ref: own });
    const colon = line.search(/: (?=\S)/);
    const content = colon >= 0 ? line.slice(colon + 2) : "";
    if (content.length <= CUT_AT) return line;
    const ref = own ?? refs.at(-1)?.ref ?? "?";
    return `${line.slice(0, colon + 2)}${content.slice(0, CUT_AT)}... [cut ${content.length - CUT_AT} more characters, readText ${ref}]`;
  });
}

/** Waits for the load event, then until the DOM has been quiet for a moment (bounded). */
async function settle(page: Page): Promise<void> {
  await page.waitForLoadState("load").catch(() => {});
  await page
    .evaluate(
      ([quiet, max]) =>
        new Promise<void>((resolve) => {
          let timer = setTimeout(done, quiet);
          const stop = setTimeout(done, max);
          const observer = new MutationObserver(() => {
            clearTimeout(timer);
            timer = setTimeout(done, quiet);
          });
          observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
          function done() {
            observer.disconnect();
            clearTimeout(timer);
            clearTimeout(stop);
            resolve();
          }
        }),
      [SETTLE_QUIET_MS, SETTLE_MAX_MS] as const,
    )
    .catch(() => {});
}
