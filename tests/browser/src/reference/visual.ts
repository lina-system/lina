// Group 4: seeing what structure cannot show. The agent gets an image and a text description of it; a scripted
// reference reads the image with `png.ts`, standing in for a model's vision.
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { escape } from "../server.ts";
import { pngSize } from "./png.ts";
import type { ToolContext } from "./tools.ts";

export interface ScreenshotOptions {
  /** Only this element. */
  ref?: string;
  /** The whole page, not only the viewport. */
  fullPage?: boolean;
  /** Draw each visible element's ref over the viewport image. */
  annotate?: boolean;
  /** Also save the PNG under this name in the run's staging folder. */
  save?: string;
}

export interface Box {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Screenshot {
  png: Buffer;
  width: number;
  height: number;
  /** With `annotate`: each drawn ref and its box in CSS pixels. */
  legend: Array<{ ref: string; role: string; name: string; box: Box }>;
  /** Where the PNG was saved, relative to the staging folder. */
  saved?: string;
}

/** What the agent receives as text next to the image. */
export const describe = (shot: Screenshot) =>
  `image ${shot.width}x${shot.height}` +
  (shot.saved ? ` saved as ${shot.saved}` : "") +
  shot.legend.map((l) => `\n${l.ref} ${l.role} "${l.name}" at ${l.box.x},${l.box.y} ${l.box.width}x${l.box.height}`).join("");

const LINE = /^\s*- ([a-z]+)(?: "((?:[^"\\]|\\.)*)")?.*\[ref=([a-z0-9]+)\].*\[box=(-?\d+),(-?\d+),(\d+),(\d+)\]/;

export async function screenshot(ctx: ToolContext, options: ScreenshotOptions): Promise<Screenshot> {
  if (options.annotate && (options.ref || options.fullPage)) throw new Error("annotate covers the viewport only");
  const page = ctx.page();
  let png: Buffer;
  let legend: Screenshot["legend"] = [];
  if (options.ref) {
    png = await (await ctx.locate({ ref: options.ref })).screenshot();
  } else {
    png = await page.screenshot({ fullPage: options.fullPage });
    if (options.annotate) {
      legend = await legendOf(page);
      png = await draw(ctx, png, legend);
    }
  }
  const size = pngSize(png);
  if (!size) throw new Error("the browser returned no PNG");
  const shot: Screenshot = { png, ...size, legend };
  if (options.save) {
    const staging = path.join(ctx.start.runDir, "staging");
    const target = path.resolve(staging, options.save);
    if (!target.startsWith(staging + path.sep)) throw new Error(`refused: ${options.save} is outside the staging folder`);
    await fs.mkdir(path.dirname(target), { recursive: true });
    await fs.writeFile(target, png);
    shot.saved = path.relative(staging, target).split(path.sep).join("/");
  }
  return shot;
}

async function legendOf(page: ReturnType<ToolContext["page"]>): Promise<Screenshot["legend"]> {
  const viewport = page.viewportSize();
  const tree = await page.ariaSnapshot({ mode: "ai", boxes: true });
  const legend: Screenshot["legend"] = [];
  for (const line of tree.split("\n")) {
    const m = LINE.exec(line);
    if (!m) continue;
    const box = { x: Number(m[4]), y: Number(m[5]), width: Number(m[6]), height: Number(m[7]) };
    const visible = box.width > 0 && box.height > 0 && (!viewport || (box.x < viewport.width && box.y < viewport.height && box.x + box.width > 0 && box.y + box.height > 0));
    if (visible) legend.push({ ref: m[3]!, role: m[1]!, name: m[2] ?? "", box });
  }
  return legend;
}

/** Draws labels over the image in a scratch page of its own, so the task's page is never touched. */
async function draw(ctx: ToolContext, png: Buffer, legend: Screenshot["legend"]): Promise<Buffer> {
  const size = pngSize(png)!;
  const scratch = await ctx.browser.newPage({ viewport: { width: size.width, height: size.height } });
  try {
    const labels = legend
      .map(
        (l) =>
          `<i style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;width:${l.box.width}px;height:${l.box.height}px;outline:1px solid #000"></i>` +
          `<b style="position:absolute;left:${l.box.x}px;top:${l.box.y}px;font:bold 11px monospace;color:#fff;background:#000;padding:0 2px">${escape(l.ref)}</b>`,
      )
      .join("");
    await scratch.setContent(
      `<body style="margin:0;position:relative;overflow:hidden"><img src="data:image/png;base64,${png.toString("base64")}" style="display:block">${labels}</body>`,
    );
    return await scratch.screenshot();
  } finally {
    await scratch.close();
  }
}

export async function clickAt(ctx: ToolContext, x: number, y: number): Promise<string> {
  const page = ctx.page();
  await page.mouse.click(x, y);
  await ctx.settle(page);
  return `clicked at ${x},${y}`;
}
