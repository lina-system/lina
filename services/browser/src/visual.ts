// Group 4. The model gets a PNG in CSS pixels and a text that describes it. An annotated screenshot draws each
// visible element's ref over the viewport image, in a scratch page, so the task's page is never touched. The same
// scratch page paints over what the page shows in sensitive fields, before the image goes anywhere.
import * as fs from "node:fs/promises";
import type { Browser, Locator, Page } from "playwright-core";
import { collect, type Sensitive } from "./contain.ts";
import { Deadline } from "./deadline.ts";
import { resolveSave } from "./files.ts";
import { ToolError } from "./protocol.ts";
import type { Secrets } from "./secrets.ts";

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
  /** How many areas of the image are painted over. */
  painted: number;
  /** What the image was masked with, for other text that goes with it. Null when a frame could not be read, because
   * what that frame holds is unknown. */
  secrets: Secrets | null;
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
  (shot.painted ? `, sensitive areas painted black: ${shot.painted}` : "") +
  shot.legend.map((l) => `\n${l.ref} ${l.role} "${l.name}" at ${l.box.x},${l.box.y} ${l.box.width}x${l.box.height}`).join("");

const LINE = /^\s*- ([a-z]+)(?: "((?:[^"\\]|\\.)*)")?.*\[ref=([a-z0-9]+)\].*\[box=(-?\d+),(-?\d+),(\d+),(\d+)\]/;

export interface ShotOptions {
  /** Only this element, already resolved by the caller. */
  element?: Locator;
  fullPage?: boolean;
  annotate?: boolean;
  save?: string;
  runDir: string;
  browser: Browser;
  /** The run's registered secrets. */
  secrets: Secrets;
  /** Takes the snapshot lines the annotation read and returns them with the host's refs. */
  onSnapshot: (lines: string[]) => string[];
}

const WITHHELD = {
  page_changed: "the page changed while it was captured",
  unreadable: "the page could not be read for sensitive fields",
  mask_failed: "its sensitive fields could not be painted over",
};

/** How long reading, capturing, naming and reading again may take together, whatever the page does. */
const SHOT_MS = 20_000;
/** How long the capture may take of it. */
const CAPTURE_MS = 10_000;

type Capture = Pick<Shot, "png" | "legend" | "painted" | "secrets"> | { withheld: keyof typeof WITHHELD };

/** The top left of the image, in CSS pixels of the page. Playwright widens an element's box to whole pixels. */
function originOf(options: ShotOptions, scroll: Sensitive["scroll"], element: Box | null): { x: number; y: number } {
  if (options.fullPage) return { x: 0, y: 0 };
  return element ? { x: Math.floor(element.x + scroll.x + 1e-3), y: Math.floor(element.y + scroll.y + 1e-3) } : scroll;
}

/** Captures the page and paints over everything on it that is sensitive. Page scripts keep running meanwhile, so the
 * sensitive set is read before and after the capture, and an image taken between two different readings is dropped. */
async function capture(page: Page, options: ShotOptions, deadline: Deadline): Promise<Capture> {
  const { element } = options;
  // The capture would scroll the element into view after the first reading.
  await element?.scrollIntoViewIfNeeded({ timeout: Math.min(CAPTURE_MS, deadline.left) });
  const read = async (earlier?: Sensitive) => {
    const sensitive = await collect(page, options.secrets, deadline, earlier);
    const box = element ? await element.boundingBox({ timeout: deadline.left }) : null;
    return { sensitive, box };
  };
  const before = await read().catch(() => null);
  if (!before) return { withheld: "unreadable" };
  const timeout = Math.min(CAPTURE_MS, deadline.left);
  const raw = element ? await element.screenshot({ scale: "css", timeout }) : await page.screenshot({ fullPage: options.fullPage, scale: "css", timeout });
  const { sensitive, box } = before;
  const lines = options.annotate ? await page.ariaSnapshot({ mode: "ai", boxes: true, timeout: deadline.left }).catch(() => null) : "";
  if (lines === null) return { withheld: "unreadable" };
  const after = await read(sensitive).catch(() => null);
  if (!after) return { withheld: "unreadable" };
  // A frame that one of the readings has not is painted whole, whatever the other found in it.
  const { unread } = after.sensitive;
  const { boxes, signature } = sensitive.view(unread);
  if (after.sensitive.view(unread).signature !== signature || JSON.stringify(after.box) !== JSON.stringify(box)) return { withheld: "page_changed" };

  const secrets = unread.size > 0 ? null : sensitive.secrets;
  const legend = options.annotate ? legendOf(page, options.onSnapshot(lines.split("\n")), sensitive.secrets, unread.size > 0) : [];
  const size = pngSize(raw);
  const origin = originOf(options, sensitive.scroll, box);
  const areas = boxes
    .map((b) => {
      const [x, y] = [Math.floor(b.x - origin.x), Math.floor(b.y - origin.y)];
      return { x, y, width: Math.ceil(b.x - origin.x + b.width) - x, height: Math.ceil(b.y - origin.y + b.height) - y };
    })
    .filter((a) => a.x < size.width && a.y < size.height && a.x + a.width > 0 && a.y + a.height > 0);
  if (areas.length === 0 && legend.length === 0) return { png: raw, legend, painted: 0, secrets };
  const png = await draw(options.browser, raw, areas, legend).catch(() => null);
  return png ? { png, legend, painted: areas.length, secrets } : { withheld: "mask_failed" };
}

export async function screenshot(page: Page, options: ShotOptions): Promise<Shot> {
  if (options.annotate && (options.element || options.fullPage)) throw new ToolError("annotate covers the viewport only");
  const target = options.save === undefined ? undefined : await resolveSave(options.runDir, options.save);
  const deadline = new Deadline(SHOT_MS);
  const taken = await capture(page, options, deadline).finally(() => deadline.stop());
  if ("withheld" in taken) throw new ToolError(`screenshot withheld, ${taken.withheld}: ${WITHHELD[taken.withheld]}; no image was returned or saved`);
  const shot: Shot = { ...taken, ...pngSize(taken.png) };
  if (target !== undefined) {
    await fs.writeFile(target.file, shot.png);
    shot.saved = target.name;
  }
  return shot;
}

function legendOf(page: Page, lines: string[], secrets: Secrets, unreadFrame: boolean): LegendEntry[] {
  const viewport = page.viewportSize();
  const legend: LegendEntry[] = [];
  /** The indent of the outermost frame the line is inside. */
  let frame: number | null = null;
  for (const line of lines) {
    const indent = line.length - line.trimStart().length;
    if (frame !== null && indent <= frame) frame = null;
    const inFrame = frame !== null;
    if (frame === null && /^\s*- iframe\b/.test(line)) frame = indent;
    const m = LINE.exec(line);
    if (!m) continue;
    const box = { x: Number(m[4]), y: Number(m[5]), width: Number(m[6]), height: Number(m[7]) };
    const visible = box.width > 0 && box.height > 0 && (!viewport || (box.x < viewport.width && box.y < viewport.height && box.x + box.width > 0 && box.y + box.height > 0));
    // What a frame that could not be read holds is unknown, so no name from inside a frame is safe then.
    const name = inFrame && unreadFrame ? "" : secrets.mask((m[2] ?? "").replace(/\\(.)/g, "$1"));
    if (visible) legend.push({ ref: m[3]!, role: m[1]!, name, box });
  }
  return legend;
}

const escapeHtml = (value: string) => value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

/** Paints the areas over the image, then the legend over both. */
async function draw(browser: Browser, png: Buffer, areas: Box[], legend: LegendEntry[]): Promise<Buffer> {
  const size = pngSize(png);
  const context = await browser.newContext({ viewport: size });
  try {
    const scratch = await context.newPage();
    const masks = areas.map((a) => `<i style="position:absolute;left:${a.x}px;top:${a.y}px;width:${a.width}px;height:${a.height}px;background:#000"></i>`).join("");
    const labels = legend
      .map(
        (l) =>
          `<i style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;width:${l.box.width}px;height:${l.box.height}px;outline:1px solid #000"></i>` +
          `<b style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;font:bold 11px monospace;color:#fff;background:#000;padding:0 2px">${escapeHtml(l.ref)}</b>`,
      )
      .join("");
    await scratch.setContent(
      `<body style="margin:0;position:relative;overflow:hidden"><img src="data:image/png;base64,${png.toString("base64")}" style="display:block">${masks}${labels}</body>`,
    );
    const drawn = await scratch.screenshot({ scale: "css" });
    const { width, height } = pngSize(drawn);
    if (width !== size.width || height !== size.height) throw new Error("the painted image has another size");
    return drawn;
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
