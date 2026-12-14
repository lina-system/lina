// A run is one task's browser state: its own browser context, tabs, snapshot cache, ref registry, observations and
// staging folder. `Runs` holds them by id. Calls of one run are served one at a time, in arrival order.
import * as fs from "node:fs/promises";
import type { Browser, BrowserContext, Locator, Page } from "playwright-core";
import { Desktop, type LaunchDesktop } from "./desktop.ts";
import { type Download, downloadsDir, listDownloads, resolveUploads, safeName, uploadsDir } from "./files.ts";
import { request } from "./http.ts";
import { type Call, firstLineOf, isDesktopInput, type Observation, parseCall, type Result, type Start, type Target, ToolError } from "./protocol.ts";
import { Refs } from "./refs.ts";
import { settle } from "./settle.ts";
import { cutLongText, diffLines, interactiveOnly, isRef } from "./text.ts";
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
}

interface Resolved {
  locator: Locator;
  /** Names the element in the result text. */
  label: string;
}

const LOCATE_TIMEOUT_MS = 10_000;
const SIGN_IN_MS = 8_000;
const DEFAULT_PROFILE = "default";
const MASK = "[secret]";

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
  readonly #browser: Browser;
  /** The run's profiles by name. Each is its own browser context, so no cookie crosses between them. */
  readonly #profiles = new Map<string, BrowserContext>();
  #profile = DEFAULT_PROFILE;
  /** Values the model must never read. Every result text, value and error has them replaced with `[secret]`. */
  readonly #secrets = new Set<string>();
  readonly #tabs = new Map<string, Tab>();
  readonly #refs = new Refs();
  readonly #snapshots = new Map<string, string[]>();
  readonly #saving: Promise<Error | null>[] = [];
  /** Dialogs the pages showed since the last call ended. Each was dismissed. */
  readonly #dialogs: string[] = [];
  #nextTab = 1;
  #active: string | null = null;
  readonly #desktop: Desktop;
  #tail: Promise<unknown> = Promise.resolve();
  #ending = false;
  #released: Promise<void> | null = null;

  private constructor(id: string, start: Start, browser: Browser, context: BrowserContext, launch?: LaunchDesktop) {
    this.id = id;
    this.#desktop = new Desktop(start, launch);
    this.start = start;
    this.#browser = browser;
    this.#profiles.set(DEFAULT_PROFILE, context);
  }

  static #newContext(browser: Browser): Promise<BrowserContext> {
    return browser.newContext({ acceptDownloads: true }).then((context) => {
      context.setDefaultTimeout(LOCATE_TIMEOUT_MS);
      return context;
    });
  }

  static async create(id: string, start: Start, browser: Browser, launch?: LaunchDesktop): Promise<Run> {
    await fs.mkdir(downloadsDir(start.runDir), { recursive: true });
    await fs.mkdir(uploadsDir(start.runDir), { recursive: true });
    return new Run(id, start, browser, await Run.#newContext(browser), launch);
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
      if (parsed.action === "hand_off") this.#desktop.handOffAccepted();
      else if (isDesktopInput(parsed) && this.#desktop.holder === "person") {
        // Refused at arrival, so it never waits in the queue for a person who may hold the desktop a long time.
        this.steps++;
        return Promise.reject(this.#record(new ToolError("the person holds the desktop: nothing was sent; wait for hand_off to return")));
      }
    }
    const epoch = this.#desktop.epoch;
    return this.#enqueue(() => this.#step(parsed, epoch));
  }

  async #step(parsed: Call | ToolError, epoch: number): Promise<Result> {
    this.steps++;
    try {
      if (parsed instanceof ToolError) throw parsed;
      const result = await this.#dispatch(parsed, epoch);
      const dialogs = this.#dialogs.splice(0);
      if (dialogs.length) result.text += `\n${dialogs.join("\n")}`;
      const masked = this.#mask(result);
      this.observations.push({ kind: masked.kind, text: masked.text });
      return masked;
    } catch (error) {
      throw this.#record(error);
    }
  }

  /** Adds the error to the observations, with the dialogs the pages showed, and returns what the model reads. */
  #record(error: unknown): ToolError {
    const dialogs = this.#dialogs.splice(0);
    const text = this.#maskText([firstLineOf(error instanceof Error ? error.message : String(error)), ...dialogs].join("\n"));
    this.observations.push({ kind: "result", text: `error: ${text}` });
    return new ToolError(text);
  }

  #maskText(text: string): string {
    for (const secret of this.#secrets) text = text.split(secret).join(MASK);
    return text;
  }

  #maskDeep(value: unknown): unknown {
    if (typeof value === "string") return this.#maskText(value);
    if (Array.isArray(value)) return value.map((v) => this.#maskDeep(v));
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, this.#maskDeep(v)]));
    return value;
  }

  #mask(result: Result): Result {
    if (this.#secrets.size === 0) return result;
    return { ...result, text: this.#maskText(result.text), ...("value" in result ? { value: this.#maskDeep(result.value) } : {}) };
  }

  /** The run ended: serves the calls already accepted, then closes every tab that is neither kept nor borrowed. */
  end(): Promise<{ steps: number; observations: Observation[] }> {
    this.#ending = true;
    return this.#enqueue(async () => {
      for (const tab of [...this.#tabs.values()]) if (!tab.keep && tab.origin !== "borrowed") await tab.page.close();
      return { steps: this.steps, observations: [...this.observations] };
    });
  }

  /** Drops everything the run left, kept tabs included, after the calls already accepted. Concurrent releases
   * wait for the same close. */
  release(): Promise<void> {
    this.#ending = true;
    this.#released ??= this.#enqueue(async () => {
      await this.#desktop.close();
      await Promise.all([...this.#profiles.values()].map((context) => context.close()));
    });
    return this.#released;
  }

  #tab(id?: string): Tab {
    const key = id ?? this.#active;
    const tab = key ? this.#tabs.get(key) : undefined;
    if (!tab) throw new ToolError(key ? `no tab ${key}` : "no tab is open");
    return tab;
  }

  #adopt(page: Page, origin: Tab["origin"], profile: string): Tab {
    const tab: Tab = { id: `t${this.#nextTab++}`, page, origin, keep: false, profile };
    this.#tabs.set(tab.id, tab);
    page.on("download", (download) => {
      const file = path.join(downloadsDir(this.start.runDir), safeName(download.suggestedFilename()));
      this.#saving.push(download.saveAs(file).then(() => null, (error: Error) => error));
    });
    page.on("dialog", (dialog) => {
      this.#dialogs.push(`dialog: ${dialog.type()} "${dialog.message()}" was dismissed`);
      // The page can close while the dialog is open, which makes dismiss fail; nothing is left to dismiss then.
      dialog.dismiss().catch(() => {});
    });
    page.on("framenavigated", () => this.#newDocument(tab.id));
    page.on("framedetached", () => this.#newDocument(tab.id));
    page.on("popup", (popup) => this.#adopt(popup, "popup", profile));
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

  async #act(target: Target, verb: string, action: (locator: Locator) => Promise<void>): Promise<Result> {
    const tab = this.#tab();
    const found = await this.#locate(tab, target, verb, true);
    await action(found.locator);
    await settle(tab.page);
    return { kind: "result", text: `${found.verb} ${found.label}` };
  }

  async #open(url: string): Promise<Tab> {
    const tab = this.#adopt(await this.#profiles.get(this.#profile)!.newPage(), "run", this.#profile);
    await tab.page.goto(url);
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
        const tab = await this.#open(call.url);
        if (!call.background || this.#active === null) this.#active = tab.id;
        return { kind: "result", text: tab.id, value: tab.id };
      }
      case "goto": {
        const tab = this.#tab();
        await tab.page.goto(call.url);
        await settle(tab.page);
        return { kind: "result", text: `${tab.id} at ${tab.page.url()}` };
      }
      case "tabs": {
        const info = await Promise.all(
          [...this.#tabs.values()].map(async (t) => ({
            id: t.id,
            url: t.page.url(),
            title: await t.page.title(),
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
        if (!this.#profiles.has(call.name)) this.#profiles.set(call.name, await Run.#newContext(this.#browser));
        this.#profile = call.name;
        return { kind: "result", text: `profile ${call.name}` };
      }
      case "sign_in":
        return this.#signIn(call.item);
      case "snapshot":
        return this.#snapshot(call);
      case "read_text": {
        const { locator } = await this.#locate(this.#tab(), { ref: call.ref }, "", false);
        return { kind: "result", text: (await locator.textContent()) ?? "" };
      }
      case "wait_for_text":
        await this.#tab().page.getByText(call.text).first().waitFor({ timeout: call.timeout_ms ?? 10_000 });
        return { kind: "result", text: `"${call.text}" is shown` };
      case "click":
        return this.#act(call, "clicked", (l) => l.click());
      case "fill":
        return this.#act(call, "filled", (l) => l.fill(call.value));
      case "select":
        return this.#act(call, `selected "${call.value}" in`, (l) => l.selectOption(call.value).then(() => {}));
      case "press": {
        if ("ref" in call || "role" in call) return this.#act(call as Target, `pressed ${call.key} on`, (l) => l.press(call.key));
        const page = this.#tab().page;
        await page.keyboard.press(call.key);
        await settle(page);
        return { kind: "result", text: `pressed ${call.key}` };
      }
      case "upload": {
        const files = await resolveUploads(this.start.runDir, call.files);
        return this.#act(call, `uploaded ${call.files.join(", ")} to`, (l) => l.setInputFiles(files));
      }
      case "screenshot":
        return this.#screenshot(call);
      case "click_at": {
        const page = this.#tab().page;
        checkPoint(page, call.x, call.y);
        await page.mouse.click(call.x, call.y);
        await settle(page);
        return { kind: "result", text: `clicked at ${call.x},${call.y}` };
      }
      case "downloads": {
        const errors = (await Promise.all(this.#saving)).filter((e) => e !== null);
        if (errors[0]) throw errors[0];
        const files: Download[] = await listDownloads(this.start.runDir);
        return { kind: "result", text: JSON.stringify(files), value: files };
      }
      case "request": {
        const context = this.#profiles.get(this.#profile)!;
        const response = await request(context.request, () => context.cookies(), call);
        return { kind: "result", text: JSON.stringify(response), value: response };
      }
    }
  }

  /** Hands the desktop and the active tab to the person through the control server and waits for them to give both
   * back. The result carries the desktop's tree as it is now, so the agent can act without another read. */
  async #handOff(reason: string): Promise<Result> {
    const tab = this.#active ? this.#tabs.get(this.#active) : undefined;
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
    if (tab && !tab.page.isClosed()) await settle(tab.page);
    const after = tab && !tab.page.isClosed() ? tab.page.url() : "";
    const text = [
      returned ? "The person gave the desktop back." : "The person did not give the desktop back: it stays theirs, and desktop input is refused until a hand_off returns.",
      ...(after ? [`Active tab ${tab!.id} is at ${after}.`] : []),
      ...(tree ? ["Desktop tree now:", tree.text] : []),
    ].join("\n");
    return { kind: "result", text, value: { returned, url: after, ...(tree ? { desktop: tree.value } : {}) } };
  }

  /** Fills the sign-in form of the active tab from a vault item of the run's LINA services. The password is
   * registered as a secret before it is typed, so no later text shows it. */
  async #signIn(name: string): Promise<Result> {
    const response = await fetch(`${this.start.control}/vault/${encodeURIComponent(name)}`);
    const item = (await response.json()) as VaultItem & { error?: string };
    if (!response.ok) throw new ToolError(item.error ?? `vault item ${name} answered ${response.status}`);
    if (item.totp) throw new ToolError(`vault item ${name} needs a one-time code: one-time codes are not served yet (#169)`);
    if (item.password !== "") {
      this.#secrets.add(item.password);
      // A result rendered as JSON shows the escaped form of a password with quotes or backslashes.
      this.#secrets.add(JSON.stringify(item.password).slice(1, -1));
    }
    const page = this.#tab().page;
    await page.getByLabel(/user|e-?mail/i).fill(item.username);
    const password = page.getByLabel("Password");
    await password.fill(item.password);
    await password.press("Enter");
    // The form going away is the sign-in finishing; a wrong password leaves it and fails here, not later.
    await password.waitFor({ state: "hidden", timeout: SIGN_IN_MS }).catch(() => {
      throw new ToolError("the sign-in form is still shown: the credentials were not accepted");
    });
    await settle(page);
    return { kind: "result", text: `signed in as ${item.username}, now at ${page.url()}` };
  }

  async #snapshot(call: Extract<Call, { action: "snapshot" }>): Promise<Result> {
    const tab = this.#tab(call.tab);
    let scoped: Locator | Page = tab.page;
    if (call.scope) scoped = isRef(call.scope) ? (await this.#locate(tab, { ref: call.scope }, "", false)).locator : tab.page.locator(call.scope);
    const raw = (await scoped.ariaSnapshot({ mode: "ai" })).split("\n");
    let lines = cutLongText(this.#refs.mint(tab.id, raw, !call.scope));
    if (call.interactive) lines = interactiveOnly(lines);
    const key = `${tab.id}|${call.scope ?? ""}|${call.interactive ? "i" : ""}`;
    const previous = this.#snapshots.get(key);
    this.#snapshots.set(key, lines);
    const header = `tab ${tab.id} ${tab.page.url()}`;
    if (!call.diff || !previous) return { kind: "snapshot", text: [header, ...lines].join("\n") };
    return { kind: "diff", text: diffLines(header, previous, lines) };
  }

  async #screenshot(call: Extract<Call, { action: "screenshot" }>): Promise<Result> {
    const tab = this.#tab();
    const element = call.ref ? (await this.#locate(tab, { ref: call.ref }, "", false)).locator : undefined;
    const shot = await screenshot(tab.page, {
      element,
      fullPage: call.full_page,
      annotate: call.annotate,
      save: call.save,
      runDir: this.start.runDir,
      browser: this.#browser,
      onSnapshot: (lines) => this.#refs.mint(tab.id, lines, true),
    });
    const value = { width: shot.width, height: shot.height, legend: shot.legend, ...(shot.saved ? { saved: shot.saved } : {}) };
    return {
      kind: "result",
      text: describe(shot),
      value,
      image: { mime: "image/png", data: shot.png.toString("base64"), width: shot.width, height: shot.height },
    };
  }
}

export class RunExists extends Error {
  constructor(id: string) {
    super(`run ${id} exists`);
  }
}

export class Runs {
  readonly #runs = new Map<string, Run>();
  /** Ids whose run is being created: taken before the first await, so two creates of one id cannot both start. */
  readonly #creating = new Set<string>();
  readonly #browser: Browser;
  readonly #launch: LaunchDesktop | undefined;

  constructor(browser: Browser, launch?: LaunchDesktop) {
    this.#browser = browser;
    this.#launch = launch;
  }

  get(id: string): Run | undefined {
    return this.#runs.get(id);
  }

  async create(id: string, start: Start): Promise<Run> {
    if (this.#runs.has(id) || this.#creating.has(id)) throw new RunExists(id);
    this.#creating.add(id);
    try {
      const run = await Run.create(id, start, this.#browser, this.#launch);
      this.#runs.set(id, run);
      return run;
    } finally {
      this.#creating.delete(id);
    }
  }

  /** Idempotent: an unknown id is already released. The run stays registered until its contexts are closed. */
  async release(id: string): Promise<void> {
    const run = this.#runs.get(id);
    if (!run) return;
    try {
      await run.release();
    } finally {
      if (this.#runs.get(id) === run) this.#runs.delete(id);
    }
  }

  async releaseAll(): Promise<void> {
    await Promise.all([...this.#runs.keys()].map((id) => this.release(id)));
  }
}
