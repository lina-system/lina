import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, type Locator, type Page, type Route, type TestInfo, type WebSocketRoute } from "@playwright/test";
import { EVENTS_PATH, EVENTS_TICKET_PATH, finalItems, routePath, type RouteName } from "../../client/src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

export const APP = "/app/?source=synthetic";
export const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", finalItems()], ["agents"], ["settingsModels"], ["quota"]];
export const phoneViewport = (page: Page) => (page.viewportSize()?.width ?? 0) < 900;

export async function gotoSynthetic(page: Page, hash = "", query = "", line: string | null = ""): Promise<void> {
  await page.goto(`${APP}${query}${hash}`);
  if (line !== null) await expect(page.getByTestId("freshness-line")).toHaveText(line);
}

/** Waits for every finite animation (sheet rise, row fade) to finish; infinite loops keep running. */
export async function settledAnimations(target: Page | Locator): Promise<void> {
  const root = "count" in target ? target : target.locator(":root");
  await root.evaluate((el) => Promise.all((el === document.documentElement ? document.getAnimations() : el.getAnimations({ subtree: true })).filter((a) => a.effect?.getComputedTiming().endTime !== Infinity).map((a) => a.finished.catch(() => undefined))));
}

export async function escapeUntilGone(page: Page, gone: Locator): Promise<void> {
  await expect(async () => {
    await page.keyboard.press("Escape");
    await expect(gone).toHaveCount(0, { timeout: 500 });
  }).toPass();
}

export async function visibleLines(locator: Locator): Promise<string[]> {
  return (await locator.innerText()).split("\n").map((line) => line.trim()).filter(Boolean);
}

export async function dragBy(page: Page, target: Locator, dx: number, dy: number): Promise<void> {
  const box = (await target.boundingBox())!;
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx / 2, y + dy / 2, { steps: 4 });
  await page.mouse.move(x + dx, y + dy, { steps: 4 });
  await page.mouse.up();
}

/** Where the phone's bottom strip starts, in viewport px (lina-app#187). */
export async function stripTop(page: Page): Promise<number> {
  return page.evaluate(() => {
    const bar = document.querySelector(".bottombar") as HTMLElement;
    if (getComputedStyle(bar).display !== "none") return bar.getBoundingClientRect().top;
    return innerHeight - (parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--keyboard-inset")) || 0);
  });
}

export async function onTop(page: Page, selector: string): Promise<boolean> {
  return page.locator(selector).first().evaluate((el) => {
    const box = el.getBoundingClientRect();
    const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
    return at !== null && (at === el || el.contains(at));
  });
}

export async function findClippedText(root: Locator | Page, ignoreSelector = ""): Promise<string[]> {
  const node = "count" in root ? root : root.locator("body");
  return node.evaluate((el, ignore) =>
    [...el.querySelectorAll<HTMLElement>("*")]
      .filter((child) => !child.closest(".visually-hidden") && (!ignore || !child.closest(ignore)) && child.getClientRects().length > 0)
      .filter((child) => {
        const s = getComputedStyle(child);
        const [wide, tall] = [s.overflowX, s.overflowY].map((v, i) => (v === "hidden" || v === "clip") && (i === 0 ? child.scrollWidth > child.clientWidth + 1 : child.scrollHeight > child.clientHeight + 1));
        if (!wide && !tall) return false;
        const box = child.getBoundingClientRect();
        const walker = document.createTreeWalker(child, NodeFilter.SHOW_TEXT);
        for (let t = walker.nextNode(); t; t = walker.nextNode()) {
          if (!t.textContent?.trim() || (t.parentElement && getComputedStyle(t.parentElement).visibility === "hidden")) continue;
          const r = document.createRange();
          r.selectNodeContents(t);
          for (const rect of r.getClientRects()) if ((wide && rect.right > box.right + 1) || (tall && rect.bottom > box.bottom + 1)) return true;
        }
        return false;
      })
      .map((child) => `${child.tagName.toLowerCase()}.${child.className}: ${child.textContent?.slice(0, 40)}`), ignoreSelector);
}

/** WCAG contrast of the element's own opaque text colour on its own opaque background colour. `bare` text is drawn without a fill, so it is read on the nearest background behind it. */
export async function drawnContrast(target: Locator, { bare = false } = {}): Promise<number> {
  return target.evaluate((el, bare) => {
    const ch = (v: string) => { const p = (v.match(/[\d.]+/g) ?? []).map(Number); if (p.length < 3 || (p.length > 3 && p[3] !== 1)) throw new Error(`not an opaque colour: ${v}`); return p.slice(0, 3); };
    const lum = (rgb: number[]) => rgb.reduce((s, v, i) => { const c = v / 255; return s + (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4) * [0.2126, 0.7152, 0.0722][i]; }, 0);
    let ground: Element = el;
    while (bare && getComputedStyle(ground).backgroundColor === "rgba(0, 0, 0, 0)" && ground.parentElement) ground = ground.parentElement;
    const [hi, lo] = [lum(ch(getComputedStyle(el).color)), lum(ch(getComputedStyle(ground).backgroundColor))].sort((a, b) => b - a);
    return (hi + 0.05) / (lo + 0.05);
  }, bare);
}

export interface ServeCoreOptions {
  routes?: readonly (readonly [RouteName, string?])[];
  prepare?: (source: SyntheticSource) => void;
  mutate?: (source: SyntheticSource, bodies: Map<string, unknown>) => void;
  transform?: (data: unknown) => unknown;
  talk?: unknown;
  onApi?: (route: Route, url: URL, source: SyntheticSource, bodies: Map<string, unknown>) => Promise<boolean> | boolean;
  onSocket?: (socket: WebSocketRoute) => void;
}

/** The app opens its event socket some time after its first screen: `socket` waits until it is open and gives the one opened last.
 * Take it before changing what the core serves: as it opens, the app reads everything again without an event. */
export function eventSocket() {
  let first!: (socket: WebSocketRoute) => void;
  let newest = new Promise<WebSocketRoute>((resolve) => { first = resolve; });
  return {
    onSocket: (socket: WebSocketRoute) => { first(socket); newest = Promise.resolve(socket); },
    socket: () => {
      let limit: NodeJS.Timeout | undefined;
      const late = new Promise<never>((_, reject) => { limit = setTimeout(() => reject(new Error("the app opened no event socket within 15 s")), 15_000); });
      return Promise.race([newest, late]).finally(() => clearTimeout(limit));
    },
  };
}

/** A core whose settings read itself warns of two values. */
export const settingsWarned: ServeCoreOptions = {
  routes: [...LIST_ROUTES, ["settings"]],
  prepare: ({ scene }) => { for (const node of Object.values(scene.settings.revisions.at(-1)!.devices!.nodes!).slice(0, 2)) node.cap = 0; },
};

export async function serveCore(page: Page, opts: ServeCoreOptions = {}): Promise<void> {
  const source = new SyntheticSource();
  opts.prepare?.(source);
  const bodies = new Map<string, unknown>();
  const transform = opts.transform ?? ((v: unknown) => v);
  for (const [name, id] of opts.routes ?? LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), transform(result.data));
  }
  opts.mutate?.(source, bodies);
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (opts.onApi && (await opts.onApi(route, url, source, bodies))) return;
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === "/api/lina/agents/ag-1/talk" && opts.talk !== undefined) return route.fulfill({ json: opts.talk });
    if (url.pathname.startsWith("/api/lina/agents/") && url.pathname.endsWith("/talk")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, (socket) => {
    socket.send(JSON.stringify({ cursor: "c1", events: [] }));
    opts.onSocket?.(socket);
  });
}

export const expectCounts = async (pairs: readonly (readonly [Locator, number])[]) => { for (const [loc, n] of pairs) await expect(loc).toHaveCount(n); };
export const expectTexts = async (pairs: readonly (readonly [Locator, string | RegExp | readonly (string | RegExp)[]])[]) => { for (const [loc, t] of pairs) await expect(loc).toHaveText(t); };
export const expectVisible = async (...locs: Locator[]) => { for (const loc of locs) await expect(loc).toBeVisible(); };
export async function sendChat(talk: Locator, message: string): Promise<void> { const f = talk.getByRole("textbox", { name: "메시지" }); await f.fill(message); await f.press("Enter"); }
export const coreEnv = () => ({ token: process.env.LINA_APP_TOKEN, store: process.env.LINA_STORE });
export const runSql = (store: string, command: string): string => execFileSync("psql", ["-XAtq", "-v", "ON_ERROR_STOP=1", `host=${store} user=lina dbname=lina`, "-c", command], { encoding: "utf8" }).trim();
export function seedSql(store: string, sqlFile: string, metaUrl: string, checkCountSql?: string): void {
  if (checkCountSql && runSql(store, checkCountSql) !== "0") return;
  execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", `host=${store} user=lina dbname=lina`, "-f", fileURLToPath(new URL(sqlFile, metaUrl))]);
}
export async function withToken(page: Page, token: string | undefined, url?: string): Promise<void> {
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  if (url) await page.goto(url);
}
export async function noCodes(codes: RegExp, ...places: Locator[]): Promise<void> {
  for (const place of places) {
    expect.soft(await place.innerText()).not.toMatch(codes);
    const labels = await place.locator("[aria-label]").evaluateAll((nodes) => nodes.map((n) => n.getAttribute("aria-label")).join("\n"));
    expect.soft(labels).not.toMatch(codes);
  }
}
export async function coreShot(page: Page, info: TestInfo, name: string, fullPage = false): Promise<void> {
  await settledAnimations(page);
  await page.screenshot({ path: process.env.LINA_SHOTS ? `${process.env.LINA_SHOTS}/${name}` : info.outputPath(name), fullPage });
}

/** Two seconds of 8 kHz mono sound, silent in its second half. */
export function wav(): Buffer {
  const rate = 8000, samples = rate * 2, file = Buffer.alloc(44 + samples, 128);
  file.write("RIFF", 0); file.writeUInt32LE(36 + samples, 4); file.write("WAVEfmt ", 8); file.writeUInt32LE(16, 16); file.writeUInt16LE(1, 20); file.writeUInt16LE(1, 22);
  file.writeUInt32LE(rate, 24); file.writeUInt32LE(rate, 28); file.writeUInt16LE(1, 32); file.writeUInt16LE(8, 34); file.write("data", 36); file.writeUInt32LE(samples, 40);
  for (let i = 0; i < rate; i += 1) file[44 + i] = 128 + Math.round(100 * Math.sin((2 * Math.PI * 220 * i) / rate));
  return file;
}
