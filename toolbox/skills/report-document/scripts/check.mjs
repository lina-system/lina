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

// The blocks of apps/web/src/markdown.tsx, which decide what a fold really hides.
const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/, QUOTE = /^ {0,3}>\s?(.*)$/, RULE = /^ {0,3}([-*_])(?:\s*\1){2,}\s*$/;
const HEADING = /^ {0,3}#{1,6}\s+(.*?)(?:\s+#+)?\s*$/, BULLET = /^\s*[-*+]\s+(.*)$/, NUMBER = /^\s*(\d{1,9})[.)]\s+(.*)$/;
const TABLE_RULE = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$/;
// Quotes and callouts nested deeper than this are taken as plain text.
const DEEPEST = 32;

const closes = (mark, line) => new RegExp(`^ {0,3}${mark[0]}{${mark.length},}\\s*(.*)$`).exec(line);

/** What the app does with a fence: hides its body, reads it as markdown of its own, or shows it as it is. */
function kindOf(name, args, body) {
  if (name === "lina:fold" && args.length) return "fold";
  if (name !== "lina:callout") return "text";
  const known = ["note", "decision", "warning"].includes(args[0]?.toLowerCase());
  if (args.length && !known && /^[a-z]+$/.test(args[0])) return "text";
  return body.join("").trim() || args.length > (known ? 1 : 0) ? "callout" : "text";
}

/** The title BlockView draws from the fence info: a fold's words after `lina:fold`, a callout's words after its kind. */
function titleOf(kind, args) {
  if (kind === "fold") return args.join(" ");
  if (kind !== "callout") return "";
  const known = ["note", "decision", "warning"].includes(args[0]?.toLowerCase());
  return (known ? args.slice(1) : args).join(" ");
}

/** The body's markdown outside every fold the app draws, one entry for each line and each block's name on it. */
function shown(body, titles = []) {
  const lines = [];
  walk(body.split(/\r\n?|\n/), null, 0, lines, titles);
  return lines;
}

function walk(input, block, depth, lines, titles) {
  const src = input.slice();
  const show = (text, name = block) => lines.push({ text, block: name });
  for (let at = 0; at < src.length; ) {
    const fence = FENCE.exec(src[at]);
    if (fence) {
      let end = at + 1, close = null;
      while (end < src.length && !(close = closes(fence[1], src[end]))) end += 1;
      const inner = src.slice(at + 1, end), [name = "", ...args] = fence[2].split(/\s+/).filter(Boolean);
      const kind = kindOf(name, args, inner);
      if (kind === "fold" || (kind === "callout" && depth < DEEPEST)) {
        const title = titleOf(kind, args);
        if (title) titles.push(title);
      }
      if (kind === "callout" && depth < DEEPEST) walk(inner, name, depth + 1, lines, titles);
      else if (kind !== "fold") for (const text of inner) show(text, name);
      const after = close?.[1].trim();
      if (after) src[end] = after;
      at = after ? end : end + 1;
    } else if (HEADING.test(src[at]) || RULE.test(src[at])) show(src[at++]);
    else if (QUOTE.test(src[at]) && depth < DEEPEST) {
      const inner = [];
      for (let quoted; (quoted = QUOTE.exec(src[at] ?? "")); at += 1) inner.push(quoted[1]);
      walk(inner, block, depth + 1, lines, titles);
    } else if (BULLET.test(src[at]) || NUMBER.test(src[at])) {
      // An indented line belongs to its item, so a fence there is text.
      const item = NUMBER.test(src[at]) ? NUMBER : BULLET;
      while (at < src.length && (item.test(src[at]) || (src[at].trim() && /^\s/.test(src[at])))) show(src[at++]);
    } else if (src[at].includes("|") && src[at + 1]?.includes("|") && TABLE_RULE.test(src[at + 1]) && src[at + 1].includes("-")) {
      show(src[at++]);
      show(src[at++]);
      while (at < src.length && src[at].includes("|") && src[at].trim()) show(src[at++]);
    } else show(src[at++]);
  }
}

/** The characters a person sees without opening a fold, counted as the `report` tool counts them. */
export function visible(body) {
  const titles = [];
  return shown(body, titles).reduce((sum, { text }) => sum + [...text].length, 0)
    + titles.reduce((sum, title) => sum + [...title].length, 0);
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
