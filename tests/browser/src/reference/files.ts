// Per-run file staging: downloads land in `staging/downloads`, uploads come only from `staging/uploads`.
import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import type { Page } from "playwright-core";
import type { ToolContext } from "./tools.ts";

export interface Download {
  /** Path relative to the staging folder, such as `downloads/report.csv`. */
  name: string;
  size: number;
  sha256: string;
}

const saving = new WeakMap<ToolContext, Promise<unknown>[]>();

const downloadsDir = (ctx: ToolContext) => path.join(ctx.start.runDir, "staging", "downloads");
const uploadsDir = (ctx: ToolContext) => path.join(ctx.start.runDir, "staging", "uploads");

/** Saves every download of the page into the run's `staging/downloads`, under its suggested file name
 * reduced to a plain name, so a hostile name cannot place a file elsewhere. */
export function attach(ctx: ToolContext, page: Page): void {
  page.on("download", (download) => {
    const name = path.basename(download.suggestedFilename()).replace(/^\.+/, "") || "download";
    const pending = saving.get(ctx) ?? [];
    pending.push(download.saveAs(path.join(downloadsDir(ctx), name)));
    saving.set(ctx, pending);
  });
}

/** Downloads saved so far, with their SHA-256. Waits for downloads still being written. */
export async function downloads(ctx: ToolContext): Promise<Download[]> {
  await Promise.all(saving.get(ctx) ?? []);
  const out: Download[] = [];
  for (const name of (await fs.readdir(downloadsDir(ctx))).sort()) {
    const data = await fs.readFile(path.join(downloadsDir(ctx), name));
    out.push({ name: `downloads/${name}`, size: data.length, sha256: createHash("sha256").update(data).digest("hex") });
  }
  return out;
}

/** Absolute paths of upload files by name: a plain name is a file of `staging/uploads`, and `downloads/<name>`
 * is a file this run downloaded, so a download can be uploaded again. Refuses a name that resolves outside its
 * folder, directly or through a symbolic link, and a name that is not a regular file. */
export async function resolveUploads(ctx: ToolContext, names: string[]): Promise<string[]> {
  return Promise.all(
    names.map(async (name) => {
      const downloaded = name.startsWith("downloads/");
      const root = await fs.realpath(downloaded ? downloadsDir(ctx) : uploadsDir(ctx));
      const real = await fs.realpath(path.resolve(root, downloaded ? name.slice("downloads/".length) : name)).catch(() => {
        throw new Error(`no upload file ${name}`);
      });
      if (!real.startsWith(root + path.sep)) throw new Error(`refused: ${name} is outside the run's upload folder`);
      if (!(await fs.stat(real)).isFile()) throw new Error(`refused: ${name} is not a file`);
      return real;
    }),
  );
}
