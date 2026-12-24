// A run is one task's browser state: its own browser context, tabs, snapshot cache, ref registry, observations and
// staging folder. `Runs` holds them by id. Calls of one run are served one at a time, in arrival order.
import * as fs from "node:fs/promises";
import { setTimeout as sleep } from "node:timers/promises";
import type { Browser, BrowserContext, Download as PageDownload, Frame, Locator, Page, Request, Route } from "playwright-core";
import { scan } from "./contain.ts";
import { Desktop, type LaunchDesktop } from "./desktop.ts";
import { type GatedBrowser, refusal } from "./egress.ts";
import { type Download, downloadsDir, listDownloads, profileDir, resolveUploads, safeName, uploadsDir } from "./files.ts";
import { type Ask, clickFollows, DOWNLOAD_WINDOW_MS, focusIn, hitAt, oauthAuthorize, typingInto } from "./guard.ts";
import { request } from "./http.ts";
import { type Leased, LeaseRules, runId } from "./lease.ts";
import { type Call, firstLineOf, isDesktopInput, type Observation, parseCall, type Result, type Start, type Target, ToolError } from "./protocol.ts";
import { Refs } from "./refs.ts";
import { Secrets } from "./secrets.ts";
import { type Redirect, watchSent } from "./sent.ts";
import { settle } from "./settle.ts";
import { cutLongText, diffLines, interactiveOnly, isRef } from "./text.ts";
import { msLeft, totp } from "./totp.ts";
import { checkPoint, describe, screenshot } from "./visual.ts";
import * as path from "node:path";

export interface Tab {
  id: string;
  page: Page;
  /** `run`: opened by the model. `popup`: opened by a page. `borrowed`: the person's own tab, never closed by the host. */
  origin: "run" | "popup" | "borrowed";
  keep: boolean;
  /** The profile (browser context) the tab lives in. */
  profile: string;
  /** Where the tab stands toward vault values. `none`: no sign-in ever reached it. `protected`: a sign-in is running
   * on it, or the last scan found a vault value; no snapshot, screenshot, text or address of it reaches the model.
   * `watched`: the last scan found none, and the next capture scans again, because the page may still hold one. */
  vault: "none" | "watched" | "protected";
  /** When the agent last called on the tab, for telling its downloads from the page's own. */
  actedAt: number;
}

/** A browser context of the run. A persistent one is a Chromium of its own on its folder in `<runDir>/profiles`, so its
 * cookies and storage outlive `close_profile`. */
interface Profile {
  context: BrowserContext;
  persistent: boolean;
}

/** Calls that read or act on a tab: the named one, or else the active one. */
const ON_TAB = new Set<Call["action"]>([
  "goto", "use", "close", "keep", "sign_in", "snapshot", "read_text", "wait_for_text", "click", "fill", "select", "press", "upload", "screenshot", "click_at",
]);

/** Something that happened outside a call. A dialog's note names its tab, and in `bare` leaves out what it said. */
interface Note {
  text: string;
  dialog?: { tab: string; bare: string };
}

interface Resolved {
  locator: Locator;
  /** Names the element in the result text. */
  label: string;
}

const LOCATE_TIMEOUT_MS = 10_000;
const SIGN_IN_MS = 8_000;
/** How many refused requests of its pages one result names. */
const REFUSED_LINES = 10;
const DEFAULT_PROFILE = "default";
/** A one-time code this close to its expiry waits for the next one. */
const CODE_MARGIN_MS = 3_000;

/** A vault item as the run's LINA services serve it. */
interface VaultItem {
  username: string;
  password: string;
  totp?: string;
}

export class Run {
  readonly id: string;
  readonly start: Start;
  steps = 0;
  readonly observations: Observation[] = [];
  /** The one a signed-in run holds opens no further profile. */
  readonly #browser: Browser | GatedBrowser;
  /** The run's profiles by name. Each is its own browser context, so no cookie crosses between them. */
  readonly #profiles = new Map<string, Profile>();
  #profile = DEFAULT_PROFILE;
  /** Values the model must never read. Every result text, value and error has them replaced with `[secret]`. */
  readonly #secrets = new Secrets();
  /** Contexts whose navigations are checked for secrets in their URLs. */
  readonly #guarded = new WeakSet<BrowserContext>();
  /** Navigations to the safe part of a blocked URL, still in flight. */
  readonly #follows = new Set<Promise<void>>();
  /** Navigation requests the host aborted to follow their redirect itself, with the redirect's status and target. */
  readonly #redirects = new WeakMap<Request, Redirect>();
  #followCount = 0;
  readonly #tabs = new Map<string, Tab>();
  readonly #refs: Refs;
  /** What the lease of a signed-in run allows. Such a run has the one profile of its lease and opens no other. */
  readonly #rules: LeaseRules | undefined;
  /** Starts the run's tab ids and refs: `g<generation>` in a signed-in run. */
  readonly #prefix: string;
  readonly #visited: (address: string) => void;
  /** The last snapshot of each view (tab, scope and mode): the only base a diff of that view compares with. */
  readonly #snapshots = new Map<string, { revision: string; lines: string[] }>();
  #nextRevision = 1;
  readonly #saving: Promise<Error | null>[] = [];
  /** What happened outside a call since the last call ended: dismissed dialogs, blocked navigations, refused
   * downloads. The next result names them. */
  readonly #notes: Note[] = [];
  /** The refused requests the next result names, and how many more there were. */
  readonly #refused = new Set<string>();
  #moreRefused = 0;
  #nextTab = 1;
  #active: string | null = null;
  /** Tabs handed to the person. No call reaches one until a hand_off of it returns. */
  readonly #held = new Set<string>();
  readonly #desktop: Desktop;
  #tail: Promise<unknown> = Promise.resolve();
  #ending = false;
  #released: Promise<void> | null = null;

  private constructor(id: string, start: Start, browser: Browser | GatedBrowser, context: BrowserContext, launch?: LaunchDesktop, rules?: LeaseRules, visited?: (address: string) => void) {
    this.id = id;
    this.#desktop = new Desktop(start, launch);
    this.start = start;
    this.#browser = browser;
    this.#profiles.set(DEFAULT_PROFILE, { context, persistent: rules !== undefined });
    this.#rules = rules;
    this.#prefix = rules ? `g${rules.lease.profile_generation}` : "";
    this.#refs = new Refs(this.#prefix);
    this.#visited = visited ?? (() => {});
    this.#noteRefusals(context);
  }

  /** A signed-in run on the profile of its lease. `visited` hears each page a tab goes to. */
  static async leased(leased: Leased, context: BrowserContext, visited: (address: string) => void): Promise<Run> {
    const browser = context.browser();
    if (!browser) throw new Error("the profile's context has no browser");
    const site = leased.lease.sites[0]!;
    const start: Start = { url: site, origins: { a: site, b: site }, control: "", runDir: leased.run_dir };
    await fs.mkdir(downloadsDir(start.runDir), { recursive: true });
    await fs.mkdir(uploadsDir(start.runDir), { recursive: true });
    context.setDefaultTimeout(LOCATE_TIMEOUT_MS);
    // The blank page Chromium starts with is no tab of this run. It stays open, because Chromium may exit with its last
    // page.
    for (const page of context.pages().slice(1)) await page.close();
    return new Run(runId(leased.lease), start, browser, context, undefined, new LeaseRules(leased.lease), visited);
  }

  static async create(id: string, start: Start, browser: GatedBrowser, launch?: LaunchDesktop): Promise<Run> {
    await fs.mkdir(downloadsDir(start.runDir), { recursive: true });
    await fs.mkdir(uploadsDir(start.runDir), { recursive: true });
    const context = await browser.newContext({ acceptDownloads: true });
    context.setDefaultTimeout(LOCATE_TIMEOUT_MS);
    return new Run(id, start, browser, context, launch);
  }

  async #newProfile(name: string, persistent: boolean): Promise<Profile> {
    if (!("openProfile" in this.#browser)) throw new ToolError("this run has the browser profile of its account and opens no other");
    const context = persistent
      ? await this.#browser.openProfile(await profileDir(this.start.runDir, name))
      : await this.#browser.newContext({ acceptDownloads: true });
    context.setDefaultTimeout(LOCATE_TIMEOUT_MS);
    this.#noteRefusals(context);
    // A persistent Chromium starts with a blank page that is no tab of the run.
    for (const page of context.pages()) await page.close();
    if (this.#secrets.size > 0) await this.#guardNavigations(context);
    return { context, persistent };
  }

  #noteRefusals(context: BrowserContext): void {
    context.on("requestfailed", (request) => this.#noteRefusal(request, request.failure()?.errorText ?? ""));
  }

  /** Names a request the gate did not let through in the next result, without its address when it may hold a secret. */
  #noteRefusal(request: Request, error: string): void {
    const page = frameOf(request)?.page();
    const tab = [...this.#tabs.values()].find((t) => t.page === page);
    this.#note(refusal(error, request.method(), (tab ? tab.vault === "none" : this.#secrets.size === 0) ? request.url() : null));
  }

  /** A page that repeats a refused request adds its line once. A page chooses what these lines name and how many there
   * are, so one result names only the first few. */
  #note(line: string | null): void {
    if (line === null || this.#refused.has(line)) return;
    if (this.#refused.size < REFUSED_LINES) this.#refused.add(line);
    else this.#moreRefused++;
  }

  /** What the next result says beside its own text. */
  #takeNotes(): string[] {
    const notes = [...this.#notes.splice(0).map((n) => n.text), ...this.#refused];
    if (this.#moreRefused > 0) notes.push(`and ${this.#moreRefused} more requests got no answer`);
    this.#refused.clear();
    this.#moreRefused = 0;
    return notes;
  }

  #enqueue<T>(work: () => Promise<T>): Promise<T> {
    const done = this.#tail.then(work);
    this.#tail = done.catch(() => {});
    return done;
  }

  /** Runs one call: counts it as a step and records what the model reads of it, error or not. Once the run is
   * ending, a call is refused and counts for nothing. */
  call(raw: unknown): Promise<Result> {
    if (this.#ending) return Promise.reject(new ToolError("the run has ended; no call is accepted"));
    let parsed: Call | ToolError;
    try {
      parsed = parseCall(raw);
    } catch (error) {
      parsed = error as ToolError;
    }
    if (!(parsed instanceof ToolError)) {
      // Refused at arrival, so it never waits in the queue for a person who may hold the desktop or tab a long time.
      if (parsed.action === "hand_off") this.#desktop.handOffAccepted();
      else if (isDesktopInput(parsed) && this.#desktop.holder === "person") {
        this.steps++;
        return Promise.reject(this.#record(new ToolError("the person holds the desktop: nothing was sent; wait for hand_off to return")));
      } else if (this.#heldBy(parsed) !== null) {
        this.steps++;
        return Promise.reject(this.#record(this.#heldError(this.#heldBy(parsed)!)));
      }
    }
    const epoch = this.#desktop.epoch;
    return this.#enqueue(() => this.#step(parsed, epoch));
  }

  async #step(parsed: Call | ToolError, epoch: number): Promise<Result> {
    this.steps++;
    try {
      if (parsed instanceof ToolError) throw parsed;
      this.#rules?.check();
      this.#acted();
      const result = await this.#dispatch(parsed, epoch);
      if (parsed.action !== "hand_off") this.#acted();
      const notes = this.#takeNotes();
      if (notes.length) result.text += `\n${notes.join("\n")}`;
      const masked = this.#mask(result);
      this.observations.push({ kind: masked.kind, text: masked.text });
      return masked;
    } catch (error) {
      throw this.#record(error);
    }
  }

  /** Adds the error to the observations, with the notes since the last call, and returns what the model reads. */
  #record(error: unknown): ToolError {
    const notes = this.#takeNotes();
    const text = this.#secrets.mask([firstLineOf(error instanceof Error ? error.message : String(error)), ...notes].join("\n"));
    this.observations.push({ kind: "result", text: `error: ${text}` });
    return new ToolError(text);
  }

  #mask(result: Result): Result {
    if (this.#secrets.size === 0) return result;
    return { ...result, text: this.#secrets.mask(result.text), ...("value" in result ? { value: this.#secrets.maskDeep(result.value) } : {}) };
  }

  /** Marks the active tab as acted on by the agent now. */
  #acted(): void {
    const tab = this.#active ? this.#tabs.get(this.#active) : undefined;
    if (tab) tab.actedAt = Date.now();
  }

  /** The tab a call reads or acts on, as it stands when the call arrives. */
  #tabOf(call: Call): string | null {
    if (!ON_TAB.has(call.action)) return null;
    return ("tab" in call && call.tab !== undefined ? call.tab : null) ?? this.#active;
  }

  /** The held tab a call would reach, as it stands when the call arrives: the tab it reads or acts on, or a tab of
   * the profile it closes. */
  #heldBy(call: Call): string | null {
    if (call.action === "close_profile") return [...this.#held].find((id) => this.#tabs.get(id)?.profile === call.name) ?? null;
    const tab = this.#tabOf(call);
    return tab !== null && this.#held.has(tab) ? tab : null;
  }

  #heldError(tab: string): ToolError {
    return new ToolError(`the person holds tab ${tab}: nothing was done; wait for hand_off to return it, or use another tab`);
  }

  /** The run ended: serves the calls already accepted, then closes every tab that is neither kept nor borrowed. */
  end(): Promise<{ steps: number; observations: Observation[] }> {
    this.#ending = true;
    return this.#enqueue(async () => {
      for (const tab of [...this.#tabs.values()]) if (!tab.keep && tab.origin !== "borrowed") await tab.page.close();
      return { steps: this.steps, observations: [...this.observations] };
    });
  }

  /** Drops everything the run left, kept tabs included, after the calls already accepted. A signed-in run ends at once:
   * its agent is gone, so no call it left goes on, and none keeps the profile from being saved. Concurrent releases
   * wait for the same close. */
  release(): Promise<void> {
    this.#ending = true;
    const close = async () => {
      await this.#desktop.close();
      await Promise.all([...this.#profiles.values()].map((profile) => profile.context.close()));
    };
    this.#released ??= this.#rules ? close() : this.#enqueue(close);
    return this.#released;
  }

  /** The tab a call names, or the active one. The tab the person holds is refused. */
  #tab(id?: string): Tab {
    const key = id ?? this.#active;
    const tab = key ? this.#tabs.get(key) : undefined;
    if (!tab) throw new ToolError(key ? `no tab ${key}` : "no tab is open");
    if (this.#held.has(tab.id)) throw this.#heldError(tab.id);
    return tab;
  }

  /** Scans a tab a sign-in reached and records what it found. */
  async #rescan(tab: Tab): Promise<void> {
    if (tab.vault !== "none") tab.vault = (await scan(tab.page, this.#secrets, false)) === "clean" ? "watched" : "protected";
  }

  /** The tab, when what it shows may reach the model. A tab a sign-in reached is scanned again first, and is refused
   * while it shows a vault value. */
  async #readable(tab: Tab): Promise<Tab> {
    await this.#rescan(tab);
    if (tab.vault === "protected") {
      throw new ToolError(`tab ${tab.id} shows a vault value since sign_in, so the host does not show it: go to another page, or hand_off to the person`);
    }
    return tab;
  }

  /** The address of a tab as the model may read it. */
  #urlOf(tab: Tab): string {
    return tab.vault === "protected" ? "[protected]" : tab.page.url();
  }

  /** A new tab. One the agent opens counts as acted on from the start, and a popup takes over its opener's state. */
  #adopt(page: Page, origin: Tab["origin"], profile: string, opener?: Tab): Tab {
    const tab: Tab = {
      id: `${this.#prefix}t${this.#nextTab++}`, page, origin, keep: false, profile, vault: opener?.vault ?? "none", actedAt: opener?.actedAt ?? Date.now(),
    };
    this.#tabs.set(tab.id, tab);
    page.on("download", (download) => this.#saving.push(this.#download(tab, download)));
    page.on("dialog", (dialog) => {
      const bare = `dialog: ${dialog.type()} was dismissed`;
      // A page a sign-in reached, or one the person types into, can print a secret in a dialog: only its kind is named then.
      const text = tab.vault !== "none" || this.#held.has(tab.id) ? bare : `dialog: ${dialog.type()} "${dialog.message()}" was dismissed`;
      this.#notes.push({ text, dialog: { tab: tab.id, bare } });
      // The page can close while the dialog is open, which makes dismiss fail; nothing is left to dismiss then.
      dialog.dismiss().catch(() => {});
    });
    page.on("websocket", (socket) =>
      socket.on("socketerror", (error) => this.#note(refusal(error, "WebSocket", tab.vault === "none" ? socket.url() : null))),
    );
    page.on("framenavigated", (frame) => {
      this.#newDocument(tab.id);
      if (frame === page.mainFrame() && tab.vault !== "protected") this.#visited(page.url());
    });
    page.on("response", (response) => {
      if (this.#rules && response.request().isNavigationRequest() && frameOf(response.request()) === page.mainFrame()) this.#rules.answered(response.url(), response.status());
    });
    page.on("framedetached", () => this.#newDocument(tab.id));
    page.on("popup", (popup) => this.#adopt(popup, "popup", profile, tab));
    page.on("close", () => {
      this.#tabs.delete(tab.id);
      this.#refs.forget(tab.id);
      this.#dropBaselines(tab.id);
      if (this.#active === tab.id) this.#active = [...this.#tabs.keys()].at(-1) ?? null;
    });
    return tab;
  }

  /** A document or frame of the tab was replaced: its refs are refused from now on and no diff compares across it. */
  #newDocument(tab: string): void {
    this.#refs.advance(tab);
    this.#dropBaselines(tab);
  }

  #dropBaselines(tab: string): void {
    for (const key of this.#snapshots.keys()) if (key.startsWith(`${tab}|`)) this.#snapshots.delete(key);
  }

  /** The element a target names on a tab. A ref minted before the document changed is refused. A ref that no
   * longer resolves in the same document is recovered only when its remembered role and name match exactly one
   * element now, and the label then says so. */
  async #locate(tab: Tab, target: Target, verb: string, recover: boolean): Promise<Resolved & { verb: string }> {
    const page = tab.page;
    if (!("ref" in target)) {
      const locator = page.getByRole(target.role as Parameters<Page["getByRole"]>[0], { name: target.name, exact: true });
      const count = await locator.count();
      if (count !== 1) throw new ToolError(`${count} elements match role ${target.role} named "${target.name}"; use a ref`);
      return { locator, label: `${target.role} "${target.name}"`, verb };
    }
    const minted = this.#refs.resolve(tab.id, target.ref);
    const byRef = page.getByRef(minted.raw);
    if ((await byRef.count()) === 1) return { locator: byRef, label: target.ref, verb };
    if (recover && minted.unique && minted.name !== "") {
      const byName = page.getByRole(minted.role as Parameters<Page["getByRole"]>[0], { name: minted.name, exact: true });
      if ((await byName.count()) === 1) {
        return { locator: byName, label: `${minted.role} "${minted.name}"`, verb: `ref ${target.ref} was stale; ${verb} the only` };
      }
    }
    throw new ToolError(`ref ${target.ref} no longer resolves; take a new snapshot`);
  }

  /** Saves a download to the staging folder. One that starts soon after the agent acted on the tab is the agent's
   * doing and needs the person's approval; a refused one is dropped. */
  async #download(tab: Tab, download: PageDownload): Promise<Error | null> {
    const name = safeName(download.suggestedFilename());
    if (Date.now() - tab.actedAt <= DOWNLOAD_WINDOW_MS) {
      const granted = await this.#ask(tab, { act: "download a file", detail: `${name} from ${new URL(download.url()).origin}` }).catch(() => false);
      if (!granted) {
        await download.cancel();
        this.#notes.push({ text: `the download of ${name} was not approved and was dropped` });
        return null;
      }
    }
    return download.saveAs(path.join(downloadsDir(this.start.runDir), name)).then(() => null, (error: Error) => error);
  }

  /** Asks the person through the run's LINA services. The request names the tab, its origin and profile, so an
   * approval covers this one action only. */
  async #ask(tab: Tab | undefined, ask: Ask): Promise<boolean> {
    this.#needsServices(`ask the person to approve: ${ask.act}`);
    const response = await fetch(`${this.start.control}/approval`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        action: ask.act,
        detail: ask.detail,
        profile: tab?.profile ?? this.#profile,
        ...(tab ? { tab: tab.id, origin: new URL(tab.page.url()).origin } : {}),
      }),
    });
    const body = (await response.json()) as { granted?: boolean; error?: string };
    if (!response.ok || typeof body.granted !== "boolean") throw new ToolError(body.error ?? `the approval answered ${response.status}`);
    return body.granted;
  }

  /** A signed-in run has no LINA services until the sign-in and the hand-over of a run bring them, so what needs the
   * person is not done. */
  #needsServices(what: string): void {
    if (this.start.control === "") throw new ToolError(`this run cannot ${what}; nothing was done. Stop here and say in the result what is needed`);
  }

  /** Goes on only when the person approves; a denial ends the call with nothing done. */
  async #confirm(tab: Tab | undefined, ask: Ask | null): Promise<void> {
    if (ask && !(await this.#ask(tab, ask))) throw new ToolError(`the person did not approve: ${ask.act} (${ask.detail}); nothing was done`);
  }

  async #typingGate(tab: Tab, field: Promise<string | null>, label: string): Promise<void> {
    const why = await field;
    if (why) await this.#confirm(tab, { act: `type into ${why}`, detail: `${label} on ${new URL(tab.page.url()).origin}` });
  }

  async #act(target: Target, verb: string, action: (locator: Locator) => Promise<void>, gate?: (tab: Tab, found: Resolved) => Promise<void>): Promise<Result> {
    const tab = this.#tab();
    const found = await this.#locate(tab, target, verb, true);
    await gate?.(tab, found);
    return this.#perform(tab, `${found.verb} ${found.label}`, () => action(found.locator));
  }

  /** Runs an action on the tab and waits until the page settles. The result names each request that sent data
   * meanwhile, with its answer. */
  async #perform(tab: Tab, done: string, action: () => Promise<void>): Promise<Result> {
    const stop = watchSent(tab.page, (request) => this.#redirects.get(request));
    try {
      await action();
      await settle(tab.page);
      await this.#followed();
    } catch (error) {
      void stop(true);
      throw error;
    }
    const sent = await stop(tab.vault === "protected");
    return { kind: "result", text: [done, ...sent].join("\n") };
  }

  async #open(url: string): Promise<Tab> {
    const tab = this.#adopt(await this.#profiles.get(this.#profile)!.context.newPage(), "run", this.#profile);
    await this.#navigate(tab.page, url);
    await settle(tab.page);
    return tab;
  }

  /** Opens the task's start page as the active tab before the agent's first call. It is the run's setup, so it
   * counts as no step and adds no observation. */
  async openStart(): Promise<void> {
    this.#active = (await this.#open(this.start.url)).id;
  }

  async #dispatch(call: Call, epoch: number): Promise<Result> {
    if (isDesktopInput(call)) return this.#desktop.input(call, epoch);
    switch (call.action) {
      case "desktop_tree":
        return this.#desktop.tree(epoch);
      case "hand_off":
        return this.#handOff(call.reason);
      case "open": {
        this.#rules?.visit(call.url);
        await this.#confirm(undefined, oauthAuthorize(call.url));
        const tab = await this.#open(call.url);
        if (!call.background || this.#active === null) this.#active = tab.id;
        return { kind: "result", text: tab.id, value: tab.id };
      }
      case "goto": {
        const tab = this.#tab();
        this.#rules?.visit(call.url);
        await this.#confirm(tab, oauthAuthorize(call.url));
        await this.#navigate(tab.page, call.url);
        await settle(tab.page);
        await this.#rescan(tab);
        return { kind: "result", text: `${tab.id} at ${this.#urlOf(tab)}` };
      }
      case "tabs": {
        const info = await Promise.all(
          [...this.#tabs.values()].map(async (t) => ({
            id: t.id,
            ...(await this.#readable(t).then(
              async () => ({ url: t.page.url(), title: await t.page.title() }),
              () => ({ url: "[protected]", title: "[protected]" }),
            )),
            profile: t.profile,
            active: t.id === this.#active,
            keep: t.keep,
            origin: t.origin,
          })),
        );
        return { kind: "result", text: JSON.stringify(info), value: info };
      }
      case "use": {
        const tab = this.#tab(call.tab);
        await tab.page.bringToFront();
        this.#active = tab.id;
        return { kind: "result", text: `active tab ${tab.id}` };
      }
      case "close": {
        const tab = this.#tab(call.tab);
        if (tab.origin === "borrowed") throw new ToolError(`${tab.id} is the person's tab; the host does not close it`);
        await tab.page.close();
        return { kind: "result", text: `closed ${tab.id}` };
      }
      case "keep":
        this.#tab(call.tab).keep = true;
        return { kind: "result", text: `${call.tab} stays open after the run` };
      case "profile": {
        const persistent = call.persistent === true;
        const open = this.#profiles.get(call.name);
        if (open && open.persistent !== persistent) {
          throw new ToolError(`profile ${call.name} is open ${open.persistent ? "as" : "but not as"} a persistent profile; close_profile it first`);
        }
        if (!open) this.#profiles.set(call.name, await this.#newProfile(call.name, persistent));
        this.#profile = call.name;
        return { kind: "result", text: `profile ${call.name}${persistent ? " (persistent)" : ""}` };
      }
      case "close_profile": {
        const profile = this.#profiles.get(call.name);
        if (call.name === DEFAULT_PROFILE) throw new ToolError("the default profile stays open");
        if (!profile) throw new ToolError(`no profile ${call.name} is open`);
        const held = this.#heldBy(call);
        if (held !== null) throw this.#heldError(held);
        await profile.context.close();
        this.#profiles.delete(call.name);
        if (this.#profile === call.name) this.#profile = DEFAULT_PROFILE;
        return { kind: "result", text: `closed profile ${call.name}${profile.persistent ? "; its saved state stays for the next profile call" : ""}` };
      }
      case "sign_in":
        return this.#signIn(call.item);
      case "approve": {
        const granted = await this.#ask(this.#active ? this.#tabs.get(this.#active) : undefined, { act: call.act, detail: call.detail });
        return { kind: "result", text: granted ? `approved: ${call.act}` : `denied: ${call.act}. Do not do it.`, value: { granted } };
      }
      case "snapshot":
        return this.#snapshot(call);
      case "read_text": {
        const { locator } = await this.#locate(await this.#readable(this.#tab()), { ref: call.ref }, "", false);
        return { kind: "result", text: (await locator.textContent()) ?? "" };
      }
      case "wait_for_text":
        await (await this.#readable(this.#tab())).page.getByText(call.text).first().waitFor({ timeout: call.timeout_ms ?? 10_000 });
        return { kind: "result", text: `"${call.text}" is shown` };
      case "click":
        return this.#act(call, "clicked", (l) => l.click(), async (tab, found) => {
          const handle = await found.locator.elementHandle();
          if (handle) await this.#confirm(tab, await clickFollows(handle));
        });
      case "fill":
        return this.#act(call, "filled", (l) => l.fill(call.value), (tab, found) => this.#typingGate(tab, typingInto(found.locator), found.label));
      case "select":
        return this.#act(call, `selected "${call.value}" in`, (l) => l.selectOption(call.value).then(() => {}), (tab, found) => this.#typingGate(tab, typingInto(found.locator), found.label));
      case "press": {
        if ("ref" in call || "role" in call) {
          return this.#act(call as Target, `pressed ${call.key} on`, (l) => l.press(call.key), (tab, found) => this.#typingGate(tab, typingInto(found.locator), found.label));
        }
        const tab = this.#tab();
        const page = tab.page;
        await this.#typingGate(tab, focusIn(page.mainFrame()), "the focused element");
        return this.#perform(tab, `pressed ${call.key}`, () => page.keyboard.press(call.key));
      }
      case "upload": {
        const files = await resolveUploads(this.start.runDir, call.files);
        return this.#act(call, `uploaded ${call.files.join(", ")} to`, (l) => l.setInputFiles(files));
      }
      case "screenshot":
        return this.#screenshot(call).catch((error) => {
          this.#maskNotes(null, null);
          throw error;
        });
      case "click_at": {
        const tab = this.#tab();
        const page = tab.page;
        checkPoint(page, call.x, call.y);
        const hit = await hitAt(page, call.x, call.y);
        if (hit) await this.#confirm(tab, await clickFollows(hit));
        return this.#perform(tab, `clicked at ${call.x},${call.y}`, () => page.mouse.click(call.x, call.y));
      }
      case "downloads": {
        const errors = (await Promise.all(this.#saving)).filter((e) => e !== null);
        if (errors[0]) throw errors[0];
        const files: Download[] = await listDownloads(this.start.runDir);
        return { kind: "result", text: JSON.stringify(files), value: files };
      }
      case "request": {
        this.#rules?.visit(call.url);
        const context = this.#profiles.get(this.#profile)!.context;
        const response = await request(context.request, () => context.cookies(), call);
        this.#rules?.answered(response.url, response.status);
        return { kind: "result", text: JSON.stringify(response), value: response };
      }
    }
  }

  /** Hands the desktop and the active tab to the person through the control server and waits for them to give both
   * back. The result carries the desktop's tree as it is now, so the agent can act without another read. */
  async #handOff(reason: string): Promise<Result> {
    this.#needsServices("hand the page to the person");
    const tab = this.#active ? this.#tabs.get(this.#active) : undefined;
    // The person holds the tab from now on; only a returned hand-over gives it back.
    if (tab) this.#held.add(tab.id);
    const url = tab?.page.url() ?? "";
    let tree;
    let returned = false;
    try {
      const desktop = this.#desktop.view;
      const response = await fetch(`${this.start.control}/handoff`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ reason, url, ...(desktop ? { desktop } : {}) }),
      });
      const body = (await response.json()) as { returned?: boolean; error?: string };
      if (!response.ok || typeof body.returned !== "boolean") throw new ToolError(body.error ?? `the hand-off answered ${response.status}`);
      returned = body.returned;
    } finally {
      tree = await this.#desktop.handOffEnded(returned);
    }
    // With the desktop the person could reach every tab. What they did there is not a change since the agent's last
    // look: the next read of each view is a full one.
    if (returned) this.#snapshots.clear();
    if (returned && tab) {
      this.#held.delete(tab.id);
    }
    if (tab && !tab.page.isClosed()) {
      await settle(tab.page);
      // The person may have left the page that showed a secret.
      await this.#rescan(tab);
    }
    const after = tab && !tab.page.isClosed() ? this.#urlOf(tab) : "";
    const text = [
      returned
        ? "The person gave the desktop back."
        : `The person did not give the desktop back: it stays theirs, and desktop input is refused until a hand_off returns.${tab ? ` Tab ${tab.id} stays theirs too, and calls on it are refused.` : ""}`,
      ...(after ? [`Active tab ${tab!.id} is at ${after}.`] : []),
      ...(tree ? ["Desktop tree now:", tree.text] : []),
    ].join("\n");
    return { kind: "result", text, value: { returned, url: after, ...(tree ? { desktop: tree.value } : {}) } };
  }

  /** Fills the sign-in form of the active tab from a vault item of the run's LINA services, and the one-time code
   * when the item has a TOTP secret and the site asks for one. The tab is protected before the vault is read, and
   * every value is registered as a secret before it is typed, so no later text shows it. Navigations whose URL
   * carries a secret are blocked from then on. After the form is gone, fields that still hold a secret are emptied
   * and the page is scanned: the tab is released only when no vault value is left on it. */
  async #signIn(name: string): Promise<Result> {
    this.#needsServices("sign in");
    const tab = this.#tab();
    tab.vault = "protected";
    const response = await fetch(`${this.start.control}/vault/${encodeURIComponent(name)}`);
    const item = (await response.json()) as VaultItem & { error?: string };
    if (!response.ok) throw new ToolError(item.error ?? `vault item ${name} answered ${response.status}`);
    this.#secrets.add(item.password);
    if (item.totp) this.#secrets.add(item.totp);
    await Promise.all([...this.#profiles.values()].map((p) => this.#guardNavigations(p.context)));
    const page = tab.page;
    await page.getByLabel(/user|e-?mail/i).fill(item.username);
    const password = page.getByLabel("Password");
    await password.fill(item.password);
    await password.press("Enter");
    if (item.totp) await this.#oneTimeCode(page, item.totp);
    // The form going away is the sign-in finishing; a wrong password leaves it and fails here, not later.
    await password.waitFor({ state: "hidden", timeout: SIGN_IN_MS }).catch(() => {
      throw new ToolError("the sign-in form is still shown: the credentials were not accepted");
    });
    await settle(page);
    await this.#followed();
    await settle(page);
    tab.vault = (await scan(page, this.#secrets, true)) === "clean" ? "watched" : "protected";
    const signed = `signed in as ${item.username}`;
    if (tab.vault === "watched") return { kind: "result", text: `${signed}, now at ${page.url()}` };
    return {
      kind: "result",
      text: `${signed}, but the page shows a vault value: tab ${tab.id} stays protected, and its snapshots, screenshots and text are refused until it shows none. Go to another page, or hand_off to the person.`,
    };
  }

  /** Types the current code of the TOTP secret when the site asks for one, on the same page or the next. A code
   * close to expiry waits for the next. */
  async #oneTimeCode(page: Page, secret: string): Promise<void> {
    const field = page.locator('input[autocomplete="one-time-code"]').or(page.getByLabel(/one-time|code/i)).first();
    if (!(await field.waitFor({ state: "visible", timeout: SIGN_IN_MS }).then(() => true, () => false))) return;
    if (msLeft() < CODE_MARGIN_MS) await sleep(msLeft());
    const code = totp(secret);
    this.#secrets.add(code, "code");
    await field.fill(code);
    await field.press("Enter");
    // On a page of its own, the code field is all that is left of the form: its going away is the sign-in finishing.
    await field.waitFor({ state: "hidden", timeout: SIGN_IN_MS }).catch(() => {
      throw new ToolError("the one-time code field is still shown: the code was not accepted");
    });
  }

  /** From the first sign-in on, every navigation of the context, and the redirects it follows, is checked: one whose
   * URL carries a secret is blocked before it is sent, so no history, log or server sees it. */
  async #guardNavigations(context: BrowserContext): Promise<void> {
    if (this.#guarded.has(context)) return;
    this.#guarded.add(context);
    // A page or context that closes while its request is routed makes the route calls fail; nothing is left to route.
    await context.route("**/*", (route, request) => this.#navigation(route, request).catch(() => {}));
  }

  /** Each navigation request of a guarded context. Playwright does not route the hops of a redirect, so the host
   * stops a redirect here and goes on to its target as a navigation of its own, which comes through here again. A
   * 307 or 308 of a request with a body is left to the browser, which keeps the body only then. */
  async #navigation(route: Route, request: Request): Promise<void> {
    if (!request.isNavigationRequest()) return route.fallback();
    if (this.#secrets.inUrl(request.url())) return this.#block(route, request, request.url());
    const response = await route.fetch({ maxRedirects: 0 }).catch((error: Error) => {
      this.#noteRefusal(request, error.message);
      return null;
    });
    // The request may have reached the server: sending it again could repeat what it did.
    if (!response) return route.abort();
    try {
      const status = response.status();
      const location = status >= 300 && status < 400 ? response.headers()["location"] : undefined;
      const next = location === undefined ? null : (URL.parse(location, request.url())?.href ?? null);
      if (next === null) return await route.fulfill({ response });
      if (this.#secrets.inUrl(next)) return await this.#block(route, request, next);
      const frame = frameOf(request);
      const keepsBody = (status === 307 || status === 308) && !["GET", "HEAD"].includes(request.method());
      if (frame === null || keepsBody) return await route.fulfill({ response });
      this.#redirects.set(request, { status, to: next });
      this.#follow(frame, next);
      await route.abort("aborted");
    } finally {
      await response.dispose();
    }
  }

  /** Blocks the navigation before it is sent. The frame goes on to the same address without the parts that carry a
   * secret, when anything is left. A popup's first navigation has no frame yet, so the popup stays blank. */
  async #block(route: Route, request: Request, url: string): Promise<void> {
    this.#notes.push({ text: "the host blocked a navigation whose address carried a vault value" });
    const frame = frameOf(request);
    const clean = this.#secrets.sanitize(url);
    if (frame !== null && clean !== null) this.#follow(frame, clean);
    await route.abort("blockedbyclient");
  }

  /** Navigates the frame on the host's behalf. Calls that navigate wait for these through `#navigate`. */
  #follow(frame: Frame, url: string): void {
    this.#followCount++;
    const follow = frame.goto(url).then(() => {}, () => {});
    this.#follows.add(follow);
    void follow.then(() => this.#follows.delete(follow));
  }

  /** Navigates the page and waits for the navigations the host went on with in its place. Its own navigation fails
   * when the host stopped it at a redirect or a blocked address; then the host's navigation is the answer. */
  async #navigate(page: Page, url: string): Promise<void> {
    const followed = this.#followCount;
    const own = await page.goto(url).then(() => null, (error: Error) => error);
    if (own && this.#followCount === followed) throw own;
    await this.#followed();
  }

  /** Waits until no navigation the host went on with is in flight; one can start another at its own redirect. */
  async #followed(): Promise<void> {
    while (this.#follows.size > 0) await Promise.all([...this.#follows]);
  }

  async #snapshot(call: Extract<Call, { action: "snapshot" }>): Promise<Result> {
    const tab = await this.#readable(this.#tab(call.tab));
    let scoped: Locator | Page = tab.page;
    if (call.scope) scoped = isRef(call.scope) ? (await this.#locate(tab, { ref: call.scope }, "", false)).locator : tab.page.locator(call.scope);
    const generation = this.#refs.generation(tab.id);
    const raw = (await scoped.ariaSnapshot({ mode: "ai" })).split("\n");
    let lines = cutLongText(this.#refs.mint(tab.id, generation, raw, !call.scope));
    if (call.interactive) lines = interactiveOnly(lines);
    const key = `${tab.id}|${call.scope ?? ""}|${call.interactive ? "i" : ""}`;
    const previous = this.#snapshots.get(key);
    const revision = `r${this.#nextRevision++}`;
    // A document replaced while it was read is no base: its lines may be the old one's.
    if (this.#refs.generation(tab.id) === generation) this.#snapshots.set(key, { revision, lines });
    const header = `tab ${tab.id} ${tab.page.url()} revision ${revision}`;
    const compare = call.base_revision === undefined ? call.diff : previous?.revision === call.base_revision;
    if (!compare || !previous) return { kind: "snapshot", text: [header, ...lines].join("\n") };
    return { kind: "diff", text: diffLines(header, previous.lines, lines) };
  }

  /** Masks the notes that go with a screenshot of the tab with what its image was masked with. A dialog of another tab,
   * or any dialog when that is not known, keeps only its kind, because it can repeat a field the host did not read. */
  #maskNotes(tab: Tab | null, secrets: Secrets | null): void {
    for (const note of this.#notes) {
      if (note.dialog && (secrets === null || note.dialog.tab !== tab?.id)) note.text = note.dialog.bare;
      else if (secrets) note.text = secrets.mask(note.text);
    }
  }

  async #screenshot(call: Extract<Call, { action: "screenshot" }>): Promise<Result> {
    const tab = await this.#readable(this.#tab());
    const element = call.ref ? (await this.#locate(tab, { ref: call.ref }, "", false)).locator : undefined;
    const generation = this.#refs.generation(tab.id);
    const shot = await screenshot(tab.page, {
      element,
      fullPage: call.full_page,
      annotate: call.annotate,
      save: call.save,
      runDir: this.start.runDir,
      browser: this.#browser,
      secrets: this.#secrets,
      onSnapshot: (lines) => this.#refs.mint(tab.id, generation, lines, true),
    });
    this.#maskNotes(tab, shot.secrets);
    const value = { width: shot.width, height: shot.height, legend: shot.legend, painted: shot.painted, ...(shot.saved ? { saved: shot.saved } : {}) };
    return {
      kind: "result",
      text: describe(shot),
      value,
      image: { mime: "image/png", data: shot.png.toString("base64"), width: shot.width, height: shot.height },
    };
  }
}

/** The frame of a navigation request. A popup's first navigation is sent before its frame exists. */
function frameOf(request: Request): Frame | null {
  try {
    return request.frame();
  } catch {
    return null;
  }
}

export class RunExists extends Error {
  constructor(id: string) {
    super(`run ${id} exists`);
  }
}

export class LeasedOnly extends Error {
  constructor() {
    super("this host serves the one signed-in run its node started it for");
  }
}

export class Runs {
  readonly #runs = new Map<string, Run>();
  /** Creations in flight by id: taken before the first await, so two creates of one id cannot both start, and a
   * release that arrives meanwhile waits for the run to exist and then closes it. */
  readonly #creating = new Map<string, Promise<Run>>();
  readonly #browser: GatedBrowser | undefined;
  readonly #launch: LaunchDesktop | undefined;

  /** Without a browser the host makes no runs: it serves only the signed-in one it was started for. */
  constructor(browser?: GatedBrowser, launch?: LaunchDesktop) {
    this.#browser = browser;
    this.#launch = launch;
  }

  get(id: string): Run | undefined {
    return this.#runs.get(id);
  }

  /** Whether callers of the API make and release runs. The node alone ends a signed-in one, so no request that a run
   * sends can free its profile early. */
  mayRelease(): void {
    if (!this.#browser) throw new LeasedOnly();
  }

  /** Serves the one signed-in run the node started this host for. */
  serve(run: Run): void {
    this.#runs.set(run.id, run);
  }

  async create(id: string, start: Start): Promise<Run> {
    this.mayRelease();
    if (this.#runs.has(id) || this.#creating.has(id)) throw new RunExists(id);
    const creating = Run.create(id, start, this.#browser!, this.#launch)
      .then((run) => {
        this.#runs.set(id, run);
        return run;
      })
      .finally(() => this.#creating.delete(id));
    this.#creating.set(id, creating);
    return creating;
  }

  /** Idempotent: an unknown id is already released, and so is one whose creation failed. The run stays registered
   * until its contexts are closed. */
  async release(id: string): Promise<void> {
    await this.#creating.get(id)?.catch(() => null);
    const run = this.#runs.get(id);
    if (!run) return;
    try {
      await run.release();
    } finally {
      if (this.#runs.get(id) === run) this.#runs.delete(id);
    }
  }

  async releaseAll(): Promise<void> {
    await Promise.all([...new Set([...this.#runs.keys(), ...this.#creating.keys()])].map((id) => this.release(id)));
  }
}
