// Per-run file staging. Downloads land in `<runDir>/staging/downloads`; uploads come only from
// `staging/uploads` or `staging/downloads`.
import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { ToolError } from "./protocol.ts";

export interface Download {
  /** Path relative to the staging folder, such as `downloads/report.csv`. */
  name: string;
  size: number;
  sha256: string;
}

export const stagingDir = (runDir: string) => path.join(runDir, "staging");
export const downloadsDir = (runDir: string) => path.join(stagingDir(runDir), "downloads");
export const uploadsDir = (runDir: string) => path.join(stagingDir(runDir), "uploads");

/** The suggested file name reduced to a plain name, so a hostile name cannot place a file elsewhere. */
export const safeName = (suggested: string) => suggested.split(/[\\/]/).pop()!.replace(/^\.+/, "") || "download";

/** Absolute real paths of upload files by name. A plain name is a file of `staging/uploads`, and
 * `downloads/<name>` is a file this run downloaded. Refuses absolute paths, `..`, anything whose real path (after
 * symbolic links) leaves both folders, and anything that is not a regular file. */
export async function resolveUploads(runDir: string, names: string[]): Promise<string[]> {
  const roots = await Promise.all([uploadsDir(runDir), downloadsDir(runDir)].map((d) => fs.realpath(d)));
  return Promise.all(
    names.map(async (name) => {
      if (path.isAbsolute(name) || name.split(/[\\/]/).includes("..")) throw new ToolError(`refused: ${name} is not a name in the upload folder`);
      const [uploads, downloads] = roots as [string, string];
      const inDownloads = name.startsWith("downloads/");
      const real = await fs.realpath(path.join(inDownloads ? downloads : uploads, inDownloads ? name.slice("downloads/".length) : name)).catch(() => {
        throw new ToolError(`no upload file ${name}`);
      });
      if (![uploads, downloads].some((root) => real.startsWith(root + path.sep))) throw new ToolError(`refused: ${name} is outside the run's upload folder`);
      if (!(await fs.stat(real)).isFile()) throw new ToolError(`refused: ${name} is not a file`);
      return real;
    }),
  );
}

/** Where `save` goes inside the staging folder. Refuses a path that leaves it, directly or through a symbolic
 * link, because `staging/uploads` may hold links to files outside the run. */
export async function resolveSave(runDir: string, save: string): Promise<{ file: string; name: string }> {
  const staging = await fs.realpath(stagingDir(runDir));
  const target = path.resolve(staging, save);
  if (!target.startsWith(staging + path.sep)) throw new ToolError(`refused: ${save} is outside the staging folder`);
  await fs.mkdir(path.dirname(target), { recursive: true });
  const parent = await fs.realpath(path.dirname(target));
  if (parent !== staging && !parent.startsWith(staging + path.sep)) throw new ToolError(`refused: ${save} is outside the staging folder`);
  if ((await fs.lstat(target).catch(() => null))?.isSymbolicLink()) throw new ToolError(`refused: ${save} is a link`);
  return { file: target, name: path.relative(staging, target).split(path.sep).join("/") };
}

export const PROFILE_NAME = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

/** The folder of a persistent profile, named after it in `<runDir>/profiles`, made private (mode 0700). Refuses a name that is
 * not a plain word, and a `profiles` folder or profile folder that is a link or leaves the run folder. */
export async function profileDir(runDir: string, name: string): Promise<string> {
  if (!PROFILE_NAME.test(name)) throw new ToolError(`refused: a persistent profile name is letters, digits, "-" and "_", not ${JSON.stringify(name)}`);
  const root = path.join(await fs.realpath(runDir), "profiles");
  for (const dir of [root, path.join(root, name)]) {
    await fs.mkdir(dir, { mode: 0o700 }).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "EEXIST") throw error;
    });
    const stat = await fs.lstat(dir);
    if (stat.isSymbolicLink() || !stat.isDirectory()) throw new ToolError(`refused: the profile folder of ${name} is not a plain folder of the run`);
  }
  const dir = path.join(root, name);
  await fs.chmod(dir, 0o700);
  return dir;
}

/** Files saved so far under `staging/downloads`, with their SHA-256. */
export async function listDownloads(runDir: string): Promise<Download[]> {
  const dir = downloadsDir(runDir);
  const out: Download[] = [];
  for (const name of (await fs.readdir(dir)).sort()) {
    const data = await fs.readFile(path.join(dir, name));
    out.push({ name: `downloads/${name}`, size: data.length, sha256: createHash("sha256").update(data).digest("hex") });
  }
  return out;
}
