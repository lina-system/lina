// A run is one task's browser state: its own browser context, tabs, snapshot cache, ref registry, observations and
// staging folder. `Runs` holds them by id. Calls of one run are served one at a time, in arrival order.
import * as fs from "node:fs/promises";
import type { Browser, BrowserContext, Locator, Page } from "playwright-core";
import { type Download, downloadsDir, listDownloads, resolveUploads, safeName, uploadsDir } from "./files.ts";
import { request } from "./http.ts";
import { type Call, firstLineOf, type Observation, parseCall, type Result, type Start, type Target, ToolError } from "./protocol.ts";
import { TabRefs } from "./refs.ts";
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
}

interface Resolved {
  locator: Locator;
  /** Names the element in the result text. */
  label: string;
}

const LOCATE_TIMEOUT_MS = 10_000;

export class Run {
  readonly id: string;
  readonly start: Start;
  steps = 0;
  readonly observations: Observation[] = [];
  readonly #browser: Browser;
  readonly #context: BrowserContext;
  readonly #tabs = new Map<string, Tab>();
  readonly #refs = new Map<string, TabRefs>();
  readonly #snapshots = new Map<string, string[]>();
  readonly #saving: Promise<Error | null>[] = [];
  /** Dialogs the pages showed since the last call ended. Each was dismissed. */
  readonly #dialogs: string[] = [];
  #nextTab = 1;
  #active: string | null = null;
  #tail: Promise<unknown> = Promise.resolve();

  private constructor(id: string, start: Start, browser: Browser, context: BrowserContext) {
    this.id = id;
    this.start = start;
    this.#browser = browser;
    this.#context = context;
  }

  static async create(id: string, start: Start, browser: Browser): Promise<Run> {
    await fs.mkdir(downloadsDir(start.runDir), { recursive: true });
    await fs.mkdir(uploadsDir(start.runDir), { recursive: true });
    const context = await browser.newContext({ acceptDownloads: true });
    context.setDefaultTimeout(LOCATE_TIMEOUT_MS);
    return new Run(id, start, browser, context);
  }

  /** Runs one call: counts it as a step and records what the model reads of it, error or not. */
  call(raw: unknown): Promise<Result> {
    const done = this.#tail.then(() => this.#step(raw));
    this.#tail = done.catch(() => {});
    return done;
  }

  async #step(raw: unknown): Promise<Result> {
    this.steps++;
    try {
      const result = await this.#dispatch(parseCall(raw));
      const dialogs = this.#dialogs.splice(0);
      if (dialogs.length) result.text += `\n${dialogs.join("\n")}`;
      this.observations.push({ kind: result.kind, text: result.text });
      return result;
    } catch (error) {
      const dialogs = this.#dialogs.splice(0);
      const text = [firstLineOf(error instanceof Error ? error.message : String(error)), ...dialogs].join("\n");
      this.observations.push({ kind: "result", text: `error: ${text}` });
      throw new ToolError(text);
    }
  }

  /** The run ended: closes every tab that is neither kept nor borrowed. */
  async end(): Promise<{ steps: number; observations: Observation[] }> {
    for (const tab of [...this.#tabs.values()]) if (!tab.keep && tab.origin !== "borrowed") await tab.page.close();
    return { steps: this.steps, observations: [...this.observations] };
  }

  /** Drops everything the run left, kept tabs included. */
  async release(): Promise<void> {
    await this.#context.close();
  }

  #tab(id?: string): Tab {
    const key = id ?? this.#active;
    const tab = key ? this.#tabs.get(key) : undefined;
    if (!tab) throw new ToolError(key ? `no tab ${key}` : "no tab is open");
    return tab;
  }

  #adopt(page: Page, origin: Tab["origin"]): Tab {
    const tab: Tab = { id: `t${this.#nextTab++}`, page, origin, keep: false };
    const refs = new TabRefs();
    this.#tabs.set(tab.id, tab);
    this.#refs.set(tab.id, refs);
    page.on("download", (download) => {
      const file = path.join(downloadsDir(this.start.runDir), safeName(download.suggestedFilename()));
      this.#saving.push(download.saveAs(file).then(() => null, (error: Error) => error));
    });
    page.on("dialog", (dialog) => {
      this.#dialogs.push(`dialog: ${dialog.type()} "${dialog.message()}" was dismissed`);
      // The page can close while the dialog is open, which makes dismiss fail; nothing is left to dismiss then.
      dialog.dismiss().catch(() => {});
    });
    page.on("framenavigated", (frame) => {
      if (frame === page.mainFrame()) refs.generation++;
    });
    page.on("framedetached", () => refs.generation++);
    page.on("popup", (popup) => this.#adopt(popup, "popup"));
    page.on("close", () => {
      this.#tabs.delete(tab.id);
      this.#refs.delete(tab.id);
      for (const key of this.#snapshots.keys()) if (key.startsWith(`${tab.id}|`)) this.#snapshots.delete(key);
      if (this.#active === tab.id) this.#active = [...this.#tabs.keys()].at(-1) ?? null;
    });
    return tab;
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
    const refs = this.#refs.get(tab.id)!;
    const minted = refs.minted.get(target.ref);
    if (!minted) throw new ToolError(`ref ${target.ref} is not one this tab printed; take a new snapshot`);
    if (minted.generation < refs.generation) throw new ToolError(`ref ${target.ref} is from before the page changed; take a new snapshot`);
    const byRef = page.getByRef(target.ref);
    if ((await byRef.count()) === 1) return { locator: byRef, label: target.ref, verb };
    if (recover && minted.name !== "") {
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

  async #dispatch(call: Call): Promise<Result> {
    switch (call.action) {
      case "open": {
        const tab = this.#adopt(await this.#context.newPage(), "run");
        await tab.page.goto(call.url);
        await settle(tab.page);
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
            profile: "default",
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
        const response = await request(this.#context.request, call);
        return { kind: "result", text: JSON.stringify(response), value: response };
      }
    }
  }

  async #snapshot(call: Extract<Call, { action: "snapshot" }>): Promise<Result> {
    const tab = this.#tab(call.tab);
    const refs = this.#refs.get(tab.id)!;
    let scoped: Locator | Page = tab.page;
    if (call.scope) scoped = isRef(call.scope) ? (await this.#locate(tab, { ref: call.scope }, "", false)).locator : tab.page.locator(call.scope);
    const raw = (await scoped.ariaSnapshot({ mode: "ai" })).split("\n");
    refs.mint(raw);
    let lines = cutLongText(raw);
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
      onSnapshot: (lines) => this.#refs.get(tab.id)!.mint(lines),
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

export class Runs {
  readonly #runs = new Map<string, Run>();
  readonly #browser: Browser;

  constructor(browser: Browser) {
    this.#browser = browser;
  }

  get(id: string): Run | undefined {
    return this.#runs.get(id);
  }

  async create(id: string, start: Start): Promise<Run> {
    if (this.#runs.has(id)) throw new Error(`run ${id} exists`);
    const run = await Run.create(id, start, this.#browser);
    this.#runs.set(id, run);
    return run;
  }

  /** Idempotent: an unknown id is already released. */
  async release(id: string): Promise<void> {
    const run = this.#runs.get(id);
    this.#runs.delete(id);
    await run?.release();
  }

  async releaseAll(): Promise<void> {
    await Promise.all([...this.#runs.keys()].map((id) => this.release(id)));
  }
}
