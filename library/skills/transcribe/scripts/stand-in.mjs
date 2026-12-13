#!/usr/bin/env node
// A `transcribe` that keeps the tool contract (../references/tool.md) with no GPU work and no model: it
// reads the tone-coded audio of synth.mjs. Tests and node checks put it on PATH as `transcribe`.

import * as fs from "node:fs";
import * as path from "node:path";

import { decode } from "./synth.mjs";

const AUDIO = new Set([".wav", ".flac", ".mp3", ".m4a", ".ogg", ".opus", ".webm"]);
const SAMPLE = "The sample this install ships.";

if (process.argv[2] === "--version") {
  console.log("transcribe 0.0.0-stand-in (reads tone-coded audio only)");
  process.exit(0);
}

fs.readFileSync(0);
for (const output of ["transcript.txt", "RESULT.md"]) fs.rmSync(output, { force: true });
if (!process.env.CUDA_VISIBLE_DEVICES) stop("no GPU given: CUDA_VISIBLE_DEVICES is empty");

const inputs = audio(".", new Set());
const parts = inputs.length === 0 ? [["sample", SAMPLE]] : inputs.map((file) => [file, read(file)]);
fs.writeFileSync("transcript.txt", parts.map(([name, text]) => `## ${name}\n${text}\n`).join("\n"));
fs.writeFileSync(
  "RESULT.md",
  `result: done\nstands: Transcribed ${parts.length} file(s) into transcript.txt.\nnext: Read transcript.txt.\nartifacts: transcript.txt\n`,
);

function audio(dir, seen) {
  const real = fs.realpathSync(dir);
  if (seen.has(real)) return [];
  seen.add(real);
  return fs
    .readdirSync(dir)
    .flatMap((name) => {
      const file = dir === "." ? name : `${dir}/${name}`;
      const stat = fs.statSync(file);
      if (stat.isDirectory()) return audio(file, seen);
      return stat.isFile() && AUDIO.has(path.extname(name).toLowerCase()) ? [file] : [];
    })
    .sort();
}

function read(file) {
  try {
    return decode(fs.readFileSync(file));
  } catch (e) {
    stop(`${file}: ${e.message}`);
  }
}

function stop(why) {
  console.error(`transcribe: ${why}`);
  process.exit(1);
}
