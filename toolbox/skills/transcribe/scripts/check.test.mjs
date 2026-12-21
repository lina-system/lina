import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { after, test } from "node:test";

import { check, readCases, wer } from "./check.mjs";
import { encode } from "./synth.mjs";

const STAND_IN = new URL("./stand-in.mjs", import.meta.url).pathname;

const made = [];
const tmp = (prefix) => made[made.push(fs.mkdtempSync(path.join(os.tmpdir(), prefix))) - 1];
after(() => made.forEach((dir) => fs.rmSync(dir, { recursive: true, force: true })));

const failing = (results) => Object.fromEntries(results.filter((r) => r.problems.length).map((r) => [r.name, r.problems]));

// A program that runs the stand-in inside a shell, with one rule of the contract broken around it.
function broken(script) {
  const dir = tmp("transcribe-broken-");
  const file = path.join(dir, "transcribe");
  fs.writeFileSync(file, `#!/bin/sh\nrun() { "${process.execPath}" "${STAND_IN}" "$@"; }\nedit() { [ ! -f transcript.txt ] || { sed -i.bak "$1" transcript.txt && rm transcript.txt.bak; }; }\n${script}\n`, { mode: 0o755 });
  return file;
}

test("the stand-in keeps every rule of the contract", () => {
  const results = check(STAND_IN, { timeout: 60 });
  assert.deepEqual(failing(results), {});
  assert.deepEqual(
    results.map((r) => r.name),
    ["version", "proof", "batch", "no-gpu", "bad-file"],
  );
  assert.equal(results[0].note, "transcribe 0.0.0-stand-in (reads tone-coded audio only)");
});

test("each broken rule fails the case that holds it, and only that case", () => {
  const cases = {
    "runs with no GPU": ['CUDA_VISIBLE_DEVICES=0 run "$@"', ["no-gpu"]],
    "leaves a file it was not asked for": ['run "$@"; s=$?; touch extra.txt; exit $s', ["batch"]],
    "writes a transcript when it fails": ['run "$@" || { echo partial > transcript.txt; exit 1; }', ["no-gpu", "bad-file"]],
    "prints more than one version line": ['[ "$1" = --version ] && { echo transcribe 1; echo built today; exit 0; }; run "$@"', ["version"]],
    "drops files from the transcript": ['run "$@" || exit; edit "/three\\.wav/,\\$d"', ["batch"]],
    "gets the words wrong": ['run "$@" || exit; edit s/Friday/Monday/', ["batch"]],
    "writes no RESULT.md": ['run "$@"; s=$?; rm -f RESULT.md; exit $s', ["proof", "batch"]],
    "keeps an earlier run's outputs when it fails": [
      'cp transcript.txt t.keep 2>/dev/null; cp RESULT.md r.keep 2>/dev/null; run "$@"; s=$?; if [ $s -ne 0 ]; then mv t.keep transcript.txt 2>/dev/null; mv r.keep RESULT.md 2>/dev/null; fi; rm -f t.keep r.keep; exit $s',
      ["bad-file"],
    ],
  };
  for (const [name, [script, expected]] of Object.entries(cases)) {
    assert.deepEqual(Object.keys(failing(check(broken(script), { timeout: 60 }))), expected, name);
  }
});

test("a folder of recordings and their words replaces the built-in cases", () => {
  const dir = tmp("transcribe-cases-");
  for (const [name, text] of [["a", "First recording."], ["b", "Second recording."]]) {
    fs.writeFileSync(path.join(dir, `${name}.wav`), encode(text));
    fs.writeFileSync(path.join(dir, `${name}.txt`), `${text}\n`);
  }
  assert.deepEqual(failing(check(STAND_IN, { cases: readCases(dir), timeout: 60 })), {});

  fs.writeFileSync(path.join(dir, "b.txt"), "Second recording, said otherwise.\n");
  const batch = failing(check(STAND_IN, { cases: readCases(dir), timeout: 60 })).batch;
  assert.match(batch.join(), /b\.wav: word error rate 0\.500 over 0/);
  assert.deepEqual(failing(check(STAND_IN, { cases: readCases(dir), maxWer: 0.5, timeout: 60 })), {});
});

test("one or two recordings still reach the linked large files, so a program that skips them fails", () => {
  for (const texts of [["First recording."], ["First recording.", "Second recording."]]) {
    const dir = tmp("transcribe-few-");
    texts.forEach((text, i) => {
      fs.writeFileSync(path.join(dir, `r${i}.wav`), encode(text));
      fs.writeFileSync(path.join(dir, `r${i}.txt`), `${text}\n`);
    });
    assert.deepEqual(failing(check(STAND_IN, { cases: readCases(dir), timeout: 60 })), {}, `${texts.length}`);
    const skipsLinks = broken('run "$@" || exit; edit "/^## large\\//,/^$/d"');
    assert.deepEqual(Object.keys(failing(check(skipsLinks, { cases: readCases(dir), timeout: 60 }))), ["batch"], `${texts.length}`);
  }
});

test("a word error rate counts substitutions, insertions and deletions over the expected words", () => {
  assert.equal(wer("Move the review, to nine.", "move the review to nine"), 0);
  assert.equal(wer("one two three four", "one too three"), 0.5);
  assert.equal(wer("one two", "one two three four"), 1);
});
