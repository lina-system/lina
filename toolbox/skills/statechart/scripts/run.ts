import { Buffer } from "node:buffer";
import { type ChildProcess, execFile, type ExecFileException, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { inspect } from "node:util";
import { boundRun, chartRun, configText, plainText } from "./backends.ts";
import {
  type Break, initialOnlyProperties, parseDot, readChecks, readConfig, readCounterexample,
  readMarks, readMessages, readSany, readSpec, readTrace, readVerdict, splitLines,
} from "./frontends.ts";
import {
  type Bug, CHART_STATES, type CheckResult, type ConfigSection, hasSection, type Lasso, LEVEL,
  type Mark, must, type Outcome, type Output, PART, type Part, type Property, RERUN_STATES,
  type Rule, ruleKey, stateRules, type Stop, type Trace, type Verdict,
} from "./ir.ts";
import { addPast, deadEnds, finder, lasso, mark, pathGraph } from "./passes.ts";

export function* fileLines(file: string) {
  const fd = fs.openSync(file, "r");
  try {
    let buf = Buffer.allocUnsafe(PART), kept = 0;
    for (;;) {
      if (kept === buf.length) buf = Buffer.concat([buf], buf.length * 2);
      const n = fs.readSync(fd, buf, kept, buf.length - kept, null); if (!n) break;
      const end = kept + n, cut = buf.lastIndexOf(10, end - 1);
      if (cut === -1) { kept = end; continue; }
      yield* splitLines(buf.toString("utf8", 0, cut)); kept = buf.copy(buf, 0, cut + 1, end);
    }
    yield* splitLines(buf.toString("utf8", 0, kept));
  } finally { fs.closeSync(fd); }
}
const TLC_TOOL = "http:tla2tools[url=https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar,checksum=sha256:936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88]@1.7.4";
const JAVA_TOOL = "java@temurin-25", SANY_ERRORS = /^\*\*\* ?(?:Errors|Abort messages|Parse Error)/m;
export const PINNED_FLAGS = ["-workers", "1", "-fp", "0", "-lncheck", "final"];
const runChild = (file: string, args: string[], options: { cwd: string; env: NodeJS.ProcessEnv }) =>
  new Promise<{ status: number | null; stdout: string; stderr: string; error: ExecFileException | undefined }>((resolve) =>
    execFile(file, args, { encoding: "utf8", maxBuffer: 1 << 30, windowsHide: true, ...options }, (error: ExecFileException | null, stdout: string, stderr: string) =>
      resolve({ status: error ? (typeof error.code === "number" ? error.code : null) : 0, stdout, stderr, error: typeof error?.code === "string" ? error : undefined })));
export const messageOf = (error: unknown) =>
  typeof error === "object" && error !== null && "message" in error && typeof error.message === "string" ? error.message : inspect(error);
const joined = (files: string[]): Output => {
  const fds = files.map((f) => fs.openSync(f, "r")), sizes = fds.map((fd) => fs.fstatSync(fd).size);
  return {
    *[Symbol.iterator]() {
      for (let f = 0; f < fds.length; f++) for (let pos = 0; pos < sizes[f];) {
        const buf = Buffer.allocUnsafe(Math.min(PART, sizes[f] - pos)), n = fs.readSync(fds[f], buf, 0, buf.length, pos);
        if (!n) break; pos += n; yield buf.subarray(0, n);
      }
    },
  };
};
const utf8 = new TextDecoder("utf-8", { ignoreBOM: true });
function* outputLines(output: Output) {
  let rest: Uint8Array = new Uint8Array(0);
  for (const part of output) {
    const buf = rest.length ? Buffer.concat([rest, part]) : part, cut = buf.lastIndexOf(10);
    if (cut === -1) { rest = buf; continue; }
    yield* splitLines(utf8.decode(buf.subarray(0, cut))); rest = buf.subarray(cut + 1);
  }
  yield* splitLines(utf8.decode(rest));
}
const messagesOf = (output: Output): Iterable<Part> => ({ [Symbol.iterator]: () => readMessages(outputLines(output)) });
type FileResult = { status: number | null; stdout: string; output: Output; error: Error | undefined };
const tlcTimeoutMs = () => {
  const raw = Number(process.env.STATECHART_TLC_TIMEOUT_MS);
  return Number.isFinite(raw) && raw > 0 ? raw : undefined;
};
const partialOutput = (files: string[]) => {
  const chunks: string[] = [];
  for (const file of files) {
    try {
      const text = fs.readFileSync(file, "utf8");
      if (text) chunks.push(text);
    } catch {}
  }
  const raw = chunks.join("");
  const rendered = [...plainText(readMessages(splitLines(raw)))].join("").trim();
  const text = rendered || raw.trim();
  return text.split("\n").slice(-40).join("\n");
};
const runToFiles = (file: string, args: string[], { out, ...options }: { out: string; cwd: string; env: NodeJS.ProcessEnv }) =>
  new Promise<FileResult>((resolve) => {
    const files = [`${out}.stdout`, `${out}.stderr`], fds = files.map((f) => fs.openSync(f, "w"));
    let child: ChildProcess;
    try { child = spawn(file, args, { ...options, stdio: ["ignore", ...fds], windowsHide: true }); } finally { for (const fd of fds) fs.closeSync(fd); }
    const limit = tlcTimeoutMs();
    let error: Error | undefined, settled = false, timer: NodeJS.Timeout | undefined, killTimer: NodeJS.Timeout | undefined;
    const settle = (code: number | null) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      if (killTimer) clearTimeout(killTimer);
      resolve({ status: error ? null : code, stdout: files[0], output: joined(files), error });
    };
    if (limit !== undefined) {
      timer = setTimeout(() => {
        const shown = partialOutput(files);
        const timeout = new Error(`timed out after ${limit} ms${shown ? `\nTLC output so far:\n${shown}` : ""}`);
        timeout.name = "TlcTimeoutError";
        error = timeout;
        child.kill("SIGKILL");
        killTimer = setTimeout(() => settle(null), 1_000);
        killTimer.unref?.();
      }, limit);
      timer.unref?.();
    }
    child.on("error", (e) => { error ??= e; if (child.pid === undefined) settle(null); });
    child.on("close", (code) => { if (child.pid !== undefined) settle(code); });
  });
async function findTlc(cwd: string) {
  const { TLA2TOOLS, JAVA } = process.env; if (TLA2TOOLS) return { jar: TLA2TOOLS, java: JAVA || "java" };
  const mise = (...args: string[]) => runChild("mise", args, { cwd, env: { ...process.env, MISE_CEILING_PATHS: cwd } });
  const where = () => Promise.all([mise("where", TLC_TOOL), mise("which", "java", "--tool", JAVA_TOOL)]);
  let found = await where();
  if (found.some((r) => r.status !== 0)) {
    const r = await mise("install", JAVA_TOOL, TLC_TOOL);
    if (r.status !== 0) throw new Error(`Cannot find TLC: mise install failed: ${r.error?.message ?? r.stderr.trim()}\nOr set TLA2TOOLS to the path of tla2tools.jar, and JAVA to a java binary (Java 11 or later).`);
    found = await where();
  }
  return { jar: path.join(found[0].stdout.trim(), "tla2tools.jar"), java: JAVA || found[1].stdout.trim() };
}
const exitClass = (s: number | null): 0 | 1 | 2 => (s === 0 ? 0 : s === 11 || s === 12 || s === 13 ? 1 : 2);
const tail = (r: FileResult) => {
  if (r.error) return r.error.message;
  const kept: string[] = []; let size = 0;
  for (const chunk of plainText(messagesOf(r.output))) { kept.push(chunk); size += chunk.length; while (size - kept[0].length >= 1 << 28) size -= kept.shift()!.length; }
  return kept.join("").trim().split("\n").slice(-30).join("\n");
};
const firstLines = (text: string) => { const lines = text.trim().split("\n"); if (lines.length > 40) lines.splice(40, Infinity, `... ${lines.length - 40} more lines`); return lines.join("\n"); };
const stopOf = (r: FileResult): Stop => {
  const errors: Part[] = [];
  for (const m of r.error ? [] : messagesOf(r.output))
    if (typeof m !== "string" && (m.level === LEVEL.ERROR || m.level === LEVEL.TLCBUG || (errors.length && m.level === LEVEL.STATE))) errors.push(m);
  return errors.length ? { status: r.status, message: firstLines([...plainText(errors)].join("")) } : { status: r.status, message: tail(r) };
};
const sanyErrors = (r: FileResult) => { if (r.error) return undefined; const text = [...plainText(messagesOf(r.output))].join(""), at = text.search(SANY_ERRORS); return at === -1 ? undefined : firstLines(text.slice(at)); };
const names = (rules: Rule[], kind: Rule["kind"]) => rules.filter((r) => r.kind === kind).map((r) => r.name);
const brokenRule = (rules: Rule[], broke: Break) =>
  broke.kind === "temporal" ? undefined : rules.find((r) => r.kind === broke.kind && (broke.kind === "deadlock" || r.name === broke.name)) ??
    (broke.kind === "invariant" ? rules.find((r) => r.kind === "property" && r.name === broke.name) : undefined);
function* only(marks: Iterable<Mark>, rules: Set<string>) { for (const { values, broken } of marks) { const kept = broken.filter((n) => rules.has(n)); if (kept.length) yield { values, broken: kept }; } }
export async function check(specFile: string, configFile: string): Promise<CheckResult> {
  const cfg = readConfig({ file: configFile, text: fs.readFileSync(configFile, "utf8") }), checks = readChecks({ configFile, config: cfg });
  const folder = path.dirname(path.resolve(specFile)), dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-"));
  try {
    const tlc = await findTlc(dir);
    const config = (name: string, sections: ConfigSection[], extra: string[]) => { fs.writeFileSync(path.join(dir, `${name}.cfg`), configText(sections, extra)); return [`-metadir`, path.join(dir, `meta-${name}`), "-config", path.join(dir, `${name}.cfg`)]; };
    const runJava = (name: string, main: string, args: string[], jvm: string[] = []) => {
      const tmp = path.join(dir, `tmp-${name}`); fs.mkdirSync(tmp);
      return runToFiles(tlc.java, [`-Djava.io.tmpdir=${tmp}`, `-DTLA-Library=${folder}`, "-Dstdout.encoding=UTF-8", "-Dstderr.encoding=UTF-8", ...jvm, "-cp", tlc.jar, main, ...args],
        { cwd: dir, out: path.join(dir, name), env: process.platform === "darwin" ? process.env : { ...process.env, LC_ALL: "C.UTF-8" } });
    };
    const xml = await runJava("sany", "tla2sany.xml.XMLExporter", ["-o", "-I", folder, path.resolve(specFile)], ["-XX:TieredStopAtLevel=1"]);
    if (xml.status !== 0) { const errors = xml.error ? undefined : sanyErrors(await runJava("sany-errors", "tla2sany.SANY", [path.resolve(specFile)], ["-XX:TieredStopAtLevel=1"])); throw new Error(`SANY could not read ${specFile} (exit ${xml.status}):\n${errors ?? tail(xml)}`); }
    const sany = readSany(fs.readFileSync(xml.stdout, "utf8")), spec = { ...readSpec({ module: path.basename(specFile, ".tla"), sany, checks }), folder };
    const rules = stateRules(spec), all = [...rules, ...spec.properties.map((name) => ({ kind: "property" as const, name }))];
    const verdicts = new Map<string, Verdict>(), decide = (rule: Rule, outcome: Outcome, r?: FileResult) => verdicts.set(ruleKey(rule), { rule, outcome, messages: r && messagesOf(r.output) });
    fs.writeFileSync(path.join(dir, "ChartBound.tla"), boundRun(spec.module));
    const failed = (r: FileResult) => new Error(`TLC could not check ${specFile} (exit ${r.status}):\n${stopOf(r).message}`);
    const groups = [all], states = { distinct: 0, initial: 0, complete: false, cut: false }; let first: FileResult | undefined, stop: Stop | undefined;
    for (let k = 1; groups.length;) {
      const group = groups[0].filter((rule) => !verdicts.has(ruleKey(rule))); if (first && !group.length) { groups.shift(); continue; }
      const name = `verdict-${k++}`, extra: string[] = [], invariants = names(group, "invariant"), properties = names(group, "property");
      if (invariants.length) extra.push(`INVARIANT ${invariants.join(" ")}`); if (properties.length) extra.push(`PROPERTY ${properties.join(" ")}`);
      const bounded = first !== undefined && !states.complete; if (bounded) extra.push("CONSTRAINT ChartBound");
      const r = await runJava(name, "tlc2.TLC", ["-tool", ...PINNED_FLAGS, ...(names(group, "deadlock").length ? [] : ["-deadlock"]), ...config(name, spec.written, extra), bounded ? "ChartBound" : spec.module]);
      if (r.error?.name === "TlcTimeoutError") throw failed(r);
      first ??= r; const { broke, distinct, initial } = readVerdict(messagesOf(r.output));
      states.distinct = Math.max(states.distinct, distinct); states.initial = Math.max(states.initial, initial);
      const rule = broke && brokenRule(group, broke), cut = bounded && distinct >= RERUN_STATES;
      if (exitClass(r.status) === 2) { stop = stopOf(r); break; }
      else if (rule) decide(rule, "broken", r);
      else if (cut && (r.status === 0 || broke?.kind === "temporal")) { states.cut = true; for (const g of group) decide(g, "not checked"); }
      else if (r.status === 0) { states.complete = true; for (const g of group) decide(g, "holds"); }
      else if (broke && properties.length) {
        if (broke.kind === "temporal") { states.complete = true; for (const g of group) if (g.kind !== "property") decide(g, "holds"); }
        const pending: Rule[][] = [], rest: Rule[] = []; for (const g of group) if (g.kind === "property") pending.push([g]); else if (!verdicts.has(ruleKey(g))) rest.push(g);
        if (pending.length === 1) decide(pending[0][0], "broken", r); else groups.splice(0, 1, rest, ...pending);
      } else throw new Error(`TLC exited ${r.status} on ${specFile}, but its output names no rule that broke:\n${tail(r)}`);
    }
    for (const rule of all) if (!verdicts.has(ruleKey(rule))) decide(rule, "not checked");
    const exit = exitClass(first!.status);
    if (exit === 2) throw failed(first!);
    const initialOnly = initialOnlyProperties(sany, spec);
    const propertiesWith = (bugOf: (trace: Trace) => Lasso | undefined): Property[] => all.filter((r) => r.kind === "property").map((rule) => {
      const v = must(verdicts, ruleKey(rule)); return { ...v, bug: v.outcome === "broken" && v.messages ? bugOf(readTrace(v.messages)) : undefined, initialOnly: initialOnly.has(rule.name) };
    });
    const common = { spec, exit, stop, states, messages: messagesOf(first!.output), rules: rules.map((r) => must(verdicts, ruleKey(r))) };
    if (states.distinct <= CHART_STATES) {
      const tag = `chart-${randomBytes(16).toString("hex")}`; fs.writeFileSync(path.join(dir, "ChartRun.tla"), chartRun(spec, tag));
      const drawn = await runJava("ChartRun", "tlc2.TLC", ["-tool", ...PINNED_FLAGS, "-deadlock", ...config("ChartRun", spec.written, ["INVARIANT ChartMark", "CONSTRAINT ChartBudget"]), "-dump", "dot,actionlabels", path.join(dir, "graph"), "ChartRun"]);
      if (drawn.error?.name === "TlcTimeoutError") throw failed(drawn);
      const file = path.join(dir, "graph.dot"); if (!fs.existsSync(file)) throw failed(drawn);
      if (readVerdict(messagesOf(drawn.output)).distinct <= CHART_STATES) {
        const graph = parseDot(fileLines(file)), find = finder(graph, spec.variables), drawing = drawn.status === 0 ? undefined : { status: drawn.status }, broken = new Set<string>();
        for (const { rule, outcome } of verdicts.values()) if (rule.kind === "invariant" && outcome === "broken") broken.add(rule.name);
        const past = mark(graph, only(readMarks(readMessages(fileLines(drawn.stdout)), tag), broken), spec.variables, rules, find), excludes = hasSection(spec, "ACTION_CONSTRAINT");
        for (const rule of rules) {
          const { outcome, messages } = must(verdicts, ruleKey(rule));
          if (rule.kind === "deadlock" && outcome === "broken" && !drawing && !hasSection(spec, "CONSTRAINT", "ACTION_CONSTRAINT")) deadEnds(graph, rule);
          if (outcome !== "broken" || !messages) continue;
          const ce = readCounterexample(messages); if (!drawing || lasso(graph, { seq: ce, loop: undefined }, spec.variables, find)) addPast(graph, ce, spec.variables, rule, past, excludes, find);
        }
        return { ...common, graph, paths: undefined, properties: propertiesWith((t) => lasso(graph, t, spec.variables, find)), drawing };
      }
    }
    const drawn = pathGraph(spec.variables), paths: Bug[] = [];
    for (const rule of rules) { const { outcome, messages } = must(verdicts, ruleKey(rule)); if (outcome === "broken" && messages) paths.push(drawn.bug(rule, readCounterexample(messages))); }
    return { ...common, graph: drawn.graph, paths, properties: propertiesWith(drawn.lasso), drawing: undefined };
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
}
