// Group 4. The model gets a PNG in CSS pixels and a text that describes it. An annotated screenshot draws each
// visible element's ref over the viewport image, in a scratch page, so the task's page is never touched.
import * as fs from "node:fs/promises";
import type { Browser, Page } from "playwright-core";
import { resolveSave } from "./files.ts";
import { ToolError } from "./protocol.ts";

export interface Box {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface LegendEntry {
  ref: string;
  role: string;
  name: string;
  box: Box;
}

export interface Shot {
  png: Buffer;
  width: number;
  height: number;
  legend: LegendEntry[];
  /** Where the PNG was saved, relative to the staging folder. */
  saved?: string;
}

export function pngSize(png: Buffer): { width: number; height: number } {
  if (png.length < 24 || png.readUInt32BE(0) !== 0x89504e47 || png.toString("latin1", 12, 16) !== "IHDR") throw new Error("the browser returned no PNG");
  return { width: png.readUInt32BE(16), height: png.readUInt32BE(20) };
}

/** What the model reads next to the image. Each legend line is `<ref> <role> "<name>" at x,y wxh`. */
export const describe = (shot: Shot) =>
  `image ${shot.width}x${shot.height}` +
  (shot.saved ? ` saved as ${shot.saved}` : "") +
  shot.legend.map((l) => `\n${l.ref} ${l.role} "${l.name}" at ${l.box.x},${l.box.y} ${l.box.width}x${l.box.height}`).join("");

const LINE = /^\s*- ([a-z]+)(?: "((?:[^"\\]|\\.)*)")?.*\[ref=([a-z0-9]+)\].*\[box=(-?\d+),(-?\d+),(\d+),(\d+)\]/;

export interface ShotOptions {
  /** Only this element, already resolved by the caller. */
  element?: { screenshot(options: { scale: "css" }): Promise<Buffer> };
  fullPage?: boolean;
  annotate?: boolean;
  save?: string;
  runDir: string;
  browser: Browser;
  /** Takes the snapshot lines the annotation read and returns them with the host's refs. */
  onSnapshot: (lines: string[]) => string[];
}

export async function screenshot(page: Page, options: ShotOptions): Promise<Shot> {
  if (options.annotate && (options.element || options.fullPage)) throw new ToolError("annotate covers the viewport only");
  // Refuse a bad save path before any work.
  const target = options.save === undefined ? undefined : await resolveSave(options.runDir, options.save);
  let png: Buffer;
  let legend: LegendEntry[] = [];
  if (options.element) {
    png = await options.element.screenshot({ scale: "css" });
  } else {
    png = await page.screenshot({ fullPage: options.fullPage, scale: "css" });
    if (options.annotate) {
      legend = await legendOf(page, options.onSnapshot);
      png = await draw(options.browser, png, legend);
    }
  }
  const shot: Shot = { png, ...pngSize(png), legend };
  if (target !== undefined) {
    await fs.writeFile(target.file, png);
    shot.saved = target.name;
  }
  return shot;
}

async function legendOf(page: Page, onSnapshot: (lines: string[]) => string[]): Promise<LegendEntry[]> {
  const viewport = page.viewportSize();
  const lines = onSnapshot((await page.ariaSnapshot({ mode: "ai", boxes: true })).split("\n"));
  const legend: LegendEntry[] = [];
  for (const line of lines) {
    const m = LINE.exec(line);
    if (!m) continue;
    const box = { x: Number(m[4]), y: Number(m[5]), width: Number(m[6]), height: Number(m[7]) };
    const visible = box.width > 0 && box.height > 0 && (!viewport || (box.x < viewport.width && box.y < viewport.height && box.x + box.width > 0 && box.y + box.height > 0));
    if (visible) legend.push({ ref: m[3]!, role: m[1]!, name: (m[2] ?? "").replace(/\\(.)/g, "$1"), box });
  }
  return legend;
}

const escapeHtml = (value: string) => value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

async function draw(browser: Browser, png: Buffer, legend: LegendEntry[]): Promise<Buffer> {
  const size = pngSize(png);
  const context = await browser.newContext({ viewport: size });
  try {
    const scratch = await context.newPage();
    const labels = legend
      .map(
        (l) =>
          `<i style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;width:${l.box.width}px;height:${l.box.height}px;outline:1px solid #000"></i>` +
          `<b style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;font:bold 11px monospace;color:#fff;background:#000;padding:0 2px">${escapeHtml(l.ref)}</b>`,
      )
      .join("");
    await scratch.setContent(
      `<body style="margin:0;position:relative;overflow:hidden"><img src="data:image/png;base64,${png.toString("base64")}" style="display:block">${labels}</body>`,
    );
    return await scratch.screenshot({ scale: "css" });
  } finally {
    await context.close();
  }
}

/** Refuses coordinates outside the viewport, where a click would land on nothing the model saw. */
export function checkPoint(page: Page, x: number, y: number): void {
  const viewport = page.viewportSize();
  if (!viewport) throw new ToolError("the page has no viewport");
  if (x < 0 || y < 0 || x >= viewport.width || y >= viewport.height) {
    throw new ToolError(`refused: ${x},${y} is outside the ${viewport.width}x${viewport.height} viewport`);
  }
}
