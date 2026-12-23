#!/usr/bin/env node
// Checks the body of a report document against LINA's rules (../SKILL.md) and measures its wording.
//
//   node check.mjs <body.md>
//
// Prints one JSON object. A problem breaks a rule and exits 1. A measure is for a reader to judge.

import * as fs from "node:fs";

export const VISIBLE_MAX = 8000;
// Words the app never shows for the state of work (BANNED_WORDS in apps/client/src/words.ts). In running
// text one can be right ("the session at three"), so a hit is a measure and no problem.
export const OUTSIDE_WORDS = [
  "세션", "일꾼", "회차", "판정", "장부", "준 기다림", "멈춤", "막힘", "끝남", "끝난", "샌 것", "심박",
  "분째", "시간째", "일째", "작업 마침", "소식이 끊김", "오래됨", "OCX",
];

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

/** The body's markdown outside every `lina:fold` block, one entry for each line and each block's name on it. */
function shown(body) {
  const open = [];
  const lines = [];
  for (const line of body.split(/\r?\n/)) {
    const found = FENCE.exec(line);
    const fence = found && !(found[1][0] === "`" && found[2].includes("`")) ? { mark: found[1], info: found[2].trim() } : null;
    const top = open.at(-1);
    if (top && fence && fence.info === "" && fence.mark[0] === top.mark[0] && fence.mark.length >= top.mark.length) {
      open.pop();
      continue;
    }
    if (fence && (!top || top.name === "lina:callout")) {
      open.push({ mark: fence.mark, name: fence.info.split(/\s+/)[0] });
      continue;
    }
    if (top?.name !== "lina:fold") lines.push({ text: line, block: top?.name ?? null });
  }
  return lines;
}

/** The characters a person sees without opening a fold, counted as the `report` tool counts them. */
export function visible(body) {
  return shown(body).reduce((sum, { text }) => sum + [...text].length, 0);
}

export function check(body) {
  const lines = shown(body);
  const problems = [];
  const count = visible(body);
  if (count > VISIBLE_MAX) problems.push(`shows ${count} characters, over ${VISIBLE_MAX}`);
  const first = body.split(/\r?\n/).find((line) => line.trim()) ?? "";
  if (!/^ {0,3}(`{3,}|~{3,})\s*lina:callout\b/.test(first)) problems.push("does not open with a conclusion box (lina:callout)");
  if (lines.some(({ text, block }) => !block && /^#{1,6}\s+부록/.test(text))) problems.push("shows its appendix outside a lina:fold block");

  const prose = lines.filter(({ block }) => block === null || block === "lina:callout").map(({ text }) => text.replace(/`[^`]*`/g, ""));
  const sentences = prose.flatMap((text) => text.split(/(?<=[.!?])\s+/)).filter((s) => /[가-힣]/.test(s) && !/^\s*(#|\|)/.test(s));
  const plain = sentences.filter((s) => /다[.!?]?["'’”)]*\s*$/.test(s)).length;
  return {
    problems,
    visible: count,
    da_endings: sentences.length ? Number((plain / sentences.length).toFixed(3)) : 0,
    outside_words: OUTSIDE_WORDS.filter((word) => prose.some((text) => text.includes(word))),
  };
}

if (import.meta.main ?? process.argv[1] === new URL(import.meta.url).pathname) {
  if (process.argv.length !== 3) {
    console.error("usage: node check.mjs <body.md>");
    process.exit(2);
  }
  const result = check(fs.readFileSync(process.argv[2], "utf8"));
  console.log(JSON.stringify(result, null, 2));
  process.exit(result.problems.length ? 1 : 0);
}
