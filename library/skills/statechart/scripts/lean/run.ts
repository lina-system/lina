import { type ChildProcess, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseFacts } from "./frontends.ts";
import { type Facts, shortName, SUPPORTED_LEAN } from "./ir.ts";
import { assertSupportedLean, miseLeanTool, parseLeanToolchain, platformKeyOf } from "./toolchain.ts";

type SpawnResult = { status: number | null; signal: NodeJS.Signals | null; stdout: string; stderr: string; error: Error | undefined };
function runChild(input: { file: string; args: string[]; cwd: string; env: NodeJS.ProcessEnv; signal: AbortSignal | undefined }): Promise<SpawnResult> {
  return new Promise<SpawnResult>((resolve) => {
    if (input.signal?.aborted) return resolve({ status: null, signal: "SIGTERM", stdout: "", stderr: "", error: new Error("aborted") });
    let child: ChildProcess;
    try { child = spawn(input.file, input.args, { cwd: input.cwd, env: input.env, stdio: ["ignore", "pipe", "pipe"], windowsHide: true }); }
    catch (error) { return resolve({ status: null, signal: null, stdout: "", stderr: "", error: error instanceof Error ? error : new Error(String(error)) }); }
    const out: string[] = [], err: string[] = [];
    child.stdout?.setEncoding("utf8").on("data", (c: string) => out.push(c));
    child.stderr?.setEncoding("utf8").on("data", (c: string) => err.push(c));
    let error: Error | undefined, settled = false;
    const onAbort = () => { try { child.kill("SIGKILL"); } catch {} };
    input.signal?.addEventListener("abort", onAbort, { once: true });
    const finish = (status: number | null, signal: NodeJS.Signals | null) => {
      if (settled) return; settled = true; input.signal?.removeEventListener("abort", onAbort);
      resolve({ status, signal, stdout: out.join(""), stderr: err.join(""), error });
    };
    child.on("error", (e) => { error = e; if (child.pid === undefined) finish(null, null); });
    child.on("close", finish);
  });
}
export function findPackageRoot(leanFile: string): { dir: string; hasLakefile: boolean; toolchainFile: string | undefined } {
  const start = path.dirname(path.resolve(leanFile));
  let cur = start, toolchainFile: string | undefined;
  for (;;) {
    const tc = path.join(cur, "lean-toolchain"); if (!toolchainFile && fs.existsSync(tc)) toolchainFile = tc;
    if (fs.existsSync(path.join(cur, "lakefile.lean")) || fs.existsSync(path.join(cur, "lakefile.toml"))) return { dir: cur, hasLakefile: true, toolchainFile };
    const parent = path.dirname(cur); if (parent === cur) return { dir: start, hasLakefile: false, toolchainFile }; cur = parent;
  }
}
const binName = (name: string) => (process.platform === "win32" ? `${name}.exe` : name);
const withBinDir = (binDir: string, base: NodeJS.ProcessEnv): NodeJS.ProcessEnv => ({
  ...base, PATH: base.PATH ? `${binDir}${process.platform === "win32" ? ";" : ":"}${base.PATH}` : binDir,
});
const parseLeanVersion = (text: string) => { const m = text.match(/version\s+(\d+\.\d+\.\d+(?:-[A-Za-z0-9._-]+)?)/); return m ? `v${m[1]}` : undefined; };
async function verifyLeanVersion(lean: string, env: NodeJS.ProcessEnv, cwd: string, wanted: string, source: string, signal: AbortSignal | undefined) {
  const probe = await runChild({ file: lean, args: ["--version"], cwd, env, signal });
  if (probe.status !== 0 || probe.error) throw new Error(`${source} failed \`lean --version\`: ${probe.stderr.trim() || probe.error?.message || `exit ${probe.status}`}`);
  const found = parseLeanVersion(probe.stdout);
  if (found !== wanted) throw new Error(`${source} is Lean ${found ?? "unknown"}, but statechart requires ${wanted}.`);
}
async function resolveToolchain(pkgDir: string, pinnedVersion: string | undefined, signal: AbortSignal | undefined) {
  const wanted = pinnedVersion ? assertSupportedLean(pinnedVersion) : SUPPORTED_LEAN, sysroot = process.env.LEAN_SYSROOT;
  if (sysroot) {
    const binDir = path.join(sysroot, "bin"), lean = path.join(binDir, binName("lean")), lake = path.join(binDir, binName("lake"));
    if (!fs.existsSync(lean) || !fs.existsSync(lake)) throw new Error(`LEAN_SYSROOT=${sysroot} is missing bin/lean or bin/lake.`);
    const env = withBinDir(binDir, process.env); await verifyLeanVersion(lean, env, pkgDir, wanted, `LEAN_SYSROOT=${sysroot}`, signal); return { lean, lake, env };
  }
  const probe = await runChild({ file: "lean", args: ["--version"], cwd: pkgDir, env: process.env, signal });
  if (probe.status === 0 && !probe.error) {
    const found = parseLeanVersion(probe.stdout);
    if (found !== wanted) throw new Error(`Lean on PATH is ${found ?? "unknown"}, but statechart requires ${wanted}. Set LEAN_SYSROOT to a ${wanted} toolchain.`);
    const lakeProbe = await runChild({ file: "lake", args: ["--version"], cwd: pkgDir, env: process.env, signal });
    if (lakeProbe.status === 0 && !lakeProbe.error) return { lean: "lean", lake: "lake", env: process.env };
  }
  const platform = platformKeyOf({ platform: process.platform, arch: process.arch }), toolSpec = platform ? miseLeanTool({ version: wanted, platform }) : undefined;
  if (toolSpec) {
    const miseEnv = { ...process.env, MISE_CEILING_PATHS: pkgDir };
    let where = await runChild({ file: "mise", args: ["where", toolSpec], cwd: pkgDir, env: miseEnv, signal });
    if (where.status !== 0 && !where.error) {
      const installed = await runChild({ file: "mise", args: ["install", toolSpec], cwd: pkgDir, env: miseEnv, signal });
      if (installed.status === 0) where = await runChild({ file: "mise", args: ["where", toolSpec], cwd: pkgDir, env: miseEnv, signal });
    }
    if (where.status === 0 && !where.error) {
      const root = where.stdout.trim();
      for (const binDir of [path.join(root, "bin"), ...fs.readdirSync(root, { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => path.join(root, e.name, "bin"))]) {
        const lean = path.join(binDir, binName("lean")), lake = path.join(binDir, binName("lake"));
        if (fs.existsSync(lean) && fs.existsSync(lake)) { const env = withBinDir(binDir, process.env); await verifyLeanVersion(lean, env, pkgDir, wanted, `mise toolchain ${toolSpec}`, signal); return { lean, lake, env }; }
      }
    }
  }
  throw new Error(`Cannot find Lean ${wanted}.\nInstall elan (https://github.com/leanprover/elan) or set LEAN_SYSROOT.`);
}
function loadPkg(file: string) {
  const absFile = path.resolve(file); if (!fs.existsSync(absFile)) throw new Error(`Cannot find Lean file ${file}.`);
  const pkg = findPackageRoot(absFile), pinnedVersion = pkg.toolchainFile ? parseLeanToolchain(fs.readFileSync(pkg.toolchainFile, "utf8")) : undefined;
  if (pinnedVersion) assertSupportedLean(pinnedVersion);
  return { absFile, pkg, pinnedVersion };
}
export async function extractFactsBatch(input: { file: string; theorems: readonly string[]; signal?: AbortSignal }): Promise<Facts[]> {
  if (!input.theorems.length) return [];
  const { absFile, pkg, pinnedVersion } = loadPkg(input.file), toolchain = await resolveToolchain(pkg.dir, pinnedVersion, input.signal);
  let setupJson: string;
  if (pkg.hasLakefile) {
    const rel = path.relative(pkg.dir, absFile), res = await runChild({ file: toolchain.lake, args: ["setup-file", rel], cwd: pkg.dir, env: toolchain.env, signal: input.signal });
    if (res.status !== 0) throw new Error(`lake setup-file failed for ${rel} (exit ${res.status}):\n${res.stderr.trim() || res.stdout.trim() || res.error?.message}`);
    setupJson = res.stdout.trim();
  } else setupJson = JSON.stringify({ name: path.basename(absFile, path.extname(absFile)), isModule: false, importArts: {}, dynlibs: [], plugins: [], options: {} });
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-lean-"));
  try {
    const setupPath = path.join(tmpDir, "setup.json"), outPath = path.join(tmpDir, "facts.ndjson");
    fs.writeFileSync(setupPath, setupJson, "utf8");
    const relFile = path.relative(pkg.dir, absFile) || path.basename(absFile);
    const res = await runChild({ file: toolchain.lean, args: ["--run", path.join(import.meta.dirname, "Extract.lean"), setupPath, outPath, relFile, ...input.theorems], cwd: pkg.dir, env: toolchain.env, signal: input.signal });
    if (res.status !== 0) throw new Error(res.stderr.trim() || res.stdout.trim() || res.error?.message || `Extract.lean failed with exit ${res.status}.`);
    const rawOut: string = fs.existsSync(outPath) ? fs.readFileSync(outPath, "utf8") : "";
    const lines = rawOut.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.length > 0);
    if (lines.length !== input.theorems.length) throw new Error(`Extract.lean returned ${lines.length} results for ${input.theorems.length} theorems in ${relFile}.`);
    return lines.map(parseFacts);
  } finally { fs.rmSync(tmpDir, { recursive: true, force: true }); }
}
export async function extractFacts(input: { file: string; theorem: string; signal?: AbortSignal }): Promise<Facts> {
  const replay = process.env.STATECHART_LEAN_REPLAY;
  if (replay) {
    const replayFile = fs.existsSync(replay) && fs.statSync(replay).isDirectory() ? path.join(replay, "facts.json") : replay;
    const facts = parseFacts(fs.readFileSync(replayFile, "utf8"));
    const targetMatches = facts.target === input.theorem || facts.target.endsWith(`.${input.theorem}`) || shortName(facts.target) === shortName(input.theorem);
    if (!targetMatches || path.basename(facts.file) !== path.basename(input.file))
      throw new Error(`STATECHART_LEAN_REPLAY facts (${facts.file} ${facts.target}) do not match requested ${path.basename(input.file)} ${input.theorem}.`);
    return facts;
  }
  const { absFile, pkg } = loadPkg(input.file), customCmd = process.env.STATECHART_LEAN_EXTRACT_CMD;
  if (customCmd) {
    const res = await runChild({ file: process.execPath, args: [customCmd, absFile, input.theorem], cwd: pkg.dir, env: process.env, signal: input.signal });
    if (res.status !== 0) throw new Error(res.stderr.trim() || `Extractor exited ${res.status}.`);
    return parseFacts(res.stdout);
  }
  return (await extractFactsBatch({ file: absFile, theorems: [input.theorem], signal: input.signal }))[0];
}
