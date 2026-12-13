#!/usr/bin/env node
// Checks a program against the tool contract (../references/tool.md), one named case per rule.
//
//   node check.mjs [--cases <dir>] [--max-wer <x>] [--gpu <index>] [--timeout <s>] <program>
//
// Without --cases the audio is synth.mjs's tone code, which only stand-in.mjs reads. A real program
// is checked with --cases: a folder of <name>.wav files, each with the words it says in <name>.txt.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

import { encode } from "./synth.mjs";

// The brief the node sends with a GPU tool's proof run.
export const PROOF_BRIEF = "Transcribe the sample this install ships, and write the text to transcript.txt.";
const BATCH_BRIEF = "Transcribe every recording in this folder.";
const SLOTS = ["after/plan/", "", "large/"];
const OUTPUTS = ["RESULT.md", "transcript.txt"];

export function synthetic() {
  return [
    ["one.wav", "The quarterly report is due on Friday."],
    ["two.wav", "Move the budget review to nine in the morning."],
    ["three.wav", "회의는 다음 주 화요일로 옮깁니다."],
  ].map(([name, text]) => ({ name, text, audio: encode(text) }));
}

export function readCases(dir) {
  const cases = fs
    .readdirSync(dir)
    .filter((n) => n.endsWith(".wav"))
    .sort()
    .map((name) => ({
      name,
      audio: fs.readFileSync(path.join(dir, name)),
      text: fs.readFileSync(path.join(dir, name.replace(/\.wav$/, ".txt")), "utf8").trim(),
    }));
  if (cases.length === 0) throw new Error(`${dir} holds no .wav case`);
  return cases;
}

/** Runs every case; each result is { name, problems, note }. The program passes when no case has a problem. */
export function check(program, { cases = synthetic(), maxWer = 0, gpu = "0", timeout = 600 } = {}) {
  const run = (folder, args, brief, withGpu) => {
    const env = { ...process.env };
    delete env.CUDA_VISIBLE_DEVICES;
    if (withGpu) Object.assign(env, { CUDA_DEVICE_ORDER: "PCI_BUS_ID", CUDA_VISIBLE_DEVICES: gpu });
    const r = spawnSync(program, args, { cwd: folder, env, input: brief, encoding: "utf8", timeout: timeout * 1000 });
    if (r.error?.code === "ETIMEDOUT") return { ...r, problem: `did not end within ${timeout} s` };
    if (r.error) return { ...r, problem: `did not start: ${r.error.message}` };
    return r;
  };
  const results = [];
  const kase = (name, body) => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), `transcribe-check-${name}-`));
    try {
      const problems = [];
      const note = body(root, problems);
      results.push({ name, problems, note });
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  };

  kase("version", (root, problems) => {
    const r = run(root, ["--version"], "", false);
    if (r.problem) return void problems.push(r.problem);
    if (r.status !== 0) problems.push(`exit ${r.status}: ${r.stderr.trim()}`);
    const lines = r.stdout.trimEnd().split("\n");
    if (lines.length !== 1 || !lines[0].startsWith("transcribe ")) {
      problems.push(`printed ${JSON.stringify(r.stdout)}, not one line starting "transcribe "`);
    }
    return lines[0];
  });

  kase("proof", (root, problems) => {
    const r = run(root, [], PROOF_BRIEF, true);
    if (r.problem) return void problems.push(r.problem);
    if (r.status !== 0) problems.push(`exit ${r.status}: ${r.stderr.trim()}`);
    const transcript = path.join(root, "transcript.txt");
    if (!fs.existsSync(transcript) || fs.statSync(transcript).size === 0) problems.push("left no transcript.txt");
    problems.push(...resultProblems(root));
  });

  kase("batch", (root, problems) => {
    const { folder, expected } = batch(root, cases);
    const before = snapshot(root);
    const r = run(folder, [], BATCH_BRIEF, true);
    if (r.problem) return void problems.push(r.problem);
    if (r.status !== 0) return void problems.push(`exit ${r.status}: ${r.stderr.trim()}`);
    const after = snapshot(root);
    for (const [file, hash] of before) {
      if (after.get(file) !== hash) problems.push(`changed or removed ${file}`);
    }
    const added = [...after.keys()].filter((f) => !before.has(f)).map((f) => path.relative("run", f));
    if (added.sort().join() !== OUTPUTS.join()) problems.push(`left ${added.join(", ") || "nothing"}, not ${OUTPUTS.join(", ")}`);
    problems.push(...resultProblems(folder));
    const got = sections(folder);
    const names = got.map(([n]) => n);
    if (names.join("\n") !== expected.map(([n]) => n).join("\n")) {
      return void problems.push(`transcript.txt names ${names.join(", ") || "no file"}; expected ${expected.map(([n]) => n).join(", ")}`);
    }
    expected.forEach(([name, text], i) => {
      const rate = wer(text, got[i][1]);
      if (rate > maxWer) problems.push(`${name}: word error rate ${rate.toFixed(3)} over ${maxWer}: "${got[i][1]}"`);
    });
  });

  kase("no-gpu", (root, problems) => {
    const { folder } = batch(root, cases);
    const r = run(folder, [], BATCH_BRIEF, false);
    if (r.problem) return void problems.push(r.problem);
    if (r.status === 0) problems.push("succeeded with no GPU given");
    problems.push(...leftovers(folder));
  });

  // The bad file arrives after a run that succeeded in the same folder, so stale outputs count as leftovers.
  kase("bad-file", (root, problems) => {
    const { folder } = batch(root, cases);
    const first = run(folder, [], BATCH_BRIEF, true);
    if (first.problem) return void problems.push(`the run before the bad file: ${first.problem}`);
    if (first.status !== 0) return void problems.push(`the run before the bad file: exit ${first.status}: ${first.stderr.trim()}`);
    fs.writeFileSync(path.join(folder, "after/plan/broken.wav"), "RIFF\0\0\0\0not audio at all");
    const r = run(folder, [], BATCH_BRIEF, true);
    if (r.problem) return void problems.push(r.problem);
    if (r.status === 0) problems.push("succeeded with a file it cannot read");
    if (!r.stderr.includes("after/plan/broken.wav")) problems.push(`stderr does not name after/plan/broken.wav: ${r.stderr.trim()}`);
    problems.push(...leftovers(folder));
  });

  return results;
}

// The run folder as the node lays it out: an upstream task's files under after/, large files as
// read-only links under large/, and a file that is not audio. Each place gets a recording however few
// the cases are.
function batch(root, cases) {
  const folder = path.join(root, "run");
  const files = path.join(root, "files");
  fs.mkdirSync(path.join(folder, "after/plan"), { recursive: true });
  fs.mkdirSync(path.join(folder, "large"));
  fs.mkdirSync(files);
  fs.writeFileSync(path.join(folder, "after/plan/notes.txt"), "Not audio.\n");
  const placed = Array.from({ length: Math.max(cases.length, SLOTS.length) }, (_, i) => cases[i % cases.length]);
  const expected = placed.map(({ name, audio, text }, i) => {
    const rel = SLOTS[i % SLOTS.length] + name;
    if (rel.startsWith("large/")) {
      const stored = path.join(files, name);
      fs.writeFileSync(stored, audio, { mode: 0o444 });
      fs.symlinkSync(stored, path.join(folder, rel));
    } else {
      fs.writeFileSync(path.join(folder, rel), audio);
    }
    return [rel, text];
  });
  return { folder, expected: expected.sort(([a], [b]) => (a < b ? -1 : 1)) };
}

function snapshot(root) {
  const seen = new Map();
  const walk = (rel) => {
    for (const name of fs.readdirSync(path.join(root, rel))) {
      const file = path.join(rel, name);
      const stat = fs.lstatSync(path.join(root, file));
      if (stat.isDirectory()) walk(file);
      else if (stat.isSymbolicLink()) seen.set(file, `-> ${fs.readlinkSync(path.join(root, file))}`);
      else seen.set(file, createHash("sha256").update(fs.readFileSync(path.join(root, file))).digest("hex"));
    }
  };
  walk("");
  return seen;
}

function resultProblems(folder) {
  const file = path.join(folder, "RESULT.md");
  if (!fs.existsSync(file)) return ["left no RESULT.md"];
  const header = fs.readFileSync(file, "utf8").split("\n\n")[0];
  const field = (key) =>
    header
      .split("\n")
      .find((l) => l.split(":")[0].trim() === key)
      ?.slice(key.length + 1)
      .trim() ?? "";
  const problems = [];
  if (field("result") !== "done") problems.push(`RESULT.md result is "${field("result")}", not done`);
  if (!field("stands") || !field("next")) problems.push("RESULT.md lacks stands or next");
  if (!field("artifacts").split(",").map((a) => a.trim()).includes("transcript.txt")) {
    problems.push("RESULT.md artifacts do not name transcript.txt");
  }
  return problems;
}

function leftovers(folder) {
  return OUTPUTS.filter((f) => fs.existsSync(path.join(folder, f))).map((f) => `left ${f} after failing`);
}

function sections(folder) {
  const file = path.join(folder, "transcript.txt");
  if (!fs.existsSync(file)) return [];
  const out = [];
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    if (line.startsWith("## ")) out.push([line.slice(3), []]);
    else out.at(-1)?.[1].push(line);
  }
  return out.map(([name, lines]) => [name, lines.join("\n").trim()]);
}

export function wer(expected, got) {
  const words = (t) => t.normalize("NFC").toLowerCase().match(/[\p{L}\p{N}']+/gu) ?? [];
  const [a, b] = [words(expected), words(got)];
  let row = Array.from({ length: b.length + 1 }, (_, j) => j);
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) {
      next[j] = Math.min(row[j] + 1, next[j - 1] + 1, row[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    row = next;
  }
  return a.length === 0 ? b.length : row[b.length] / a.length;
}

if (import.meta.main ?? process.argv[1] === new URL(import.meta.url).pathname) {
  const args = process.argv.slice(2);
  const opts = {};
  while (args.length > 1) {
    const [flag, value] = args.splice(0, 2);
    if (flag === "--cases") opts.cases = readCases(value);
    else if (flag === "--max-wer") opts.maxWer = Number(value);
    else if (flag === "--gpu") opts.gpu = value;
    else if (flag === "--timeout") opts.timeout = Number(value);
    else throw new Error(`unknown flag ${flag}`);
  }
  if (args.length !== 1) {
    console.error("usage: node check.mjs [--cases <dir>] [--max-wer <x>] [--gpu <index>] [--timeout <s>] <program>");
    process.exit(2);
  }
  const results = check(args[0], opts);
  for (const { name, problems, note } of results) {
    console.log(problems.length ? `FAIL ${name}: ${problems.join("; ")}` : `ok ${name}${note ? `: ${note}` : ""}`);
  }
  process.exit(results.some((r) => r.problems.length) ? 1 : 0);
}
