import type { Run } from "../api/client";
import { say } from "../language";
import { runWord, SEP } from "../words";
import words from "./run-lines.json" with { type: "json" };

/** What a run line the core writes in English reads as here. */
export const RUN_LINES = say("RUN_LINES", words);
const translations = new Map(Object.entries(RUN_LINES));

function fixedLine(text: string) {
  const template = text.replace(/\d+/g, "{}");
  const translated = translations.get(template);
  if (!translated || text.includes("{}")) return text;
  const counts = text.match(/\d+/g) ?? [];
  let index = 0;
  return translated.replaceAll("{}", () => counts[index++]);
}

export function runStatus(run: Run) {
  const state = runWord(run);
  if (!run.line) return state;
  const quiet = /, last activity (\d+) minutes ago\.$/.exec(run.line);
  const summary = quiet ? run.line.slice(0, quiet.index) : run.line;
  const sentence = quiet ? `${summary}.` : summary;
  const translated = fixedLine(sentence);
  const line = translated === sentence ? summary : translated;
  return [state, line === state ? null : line, quiet && fixedLine(quiet[0])].filter(Boolean).join(SEP);
}
