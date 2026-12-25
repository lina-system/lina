import { plainLine } from "../markdown";

const CHARS_PER_MINUTE = 500;

/** The minutes a report takes to read, from the text it shows: markup, link addresses and a diagram's source do not count. */
export function readingMinutes(body: string): number {
  const text = body.replace(/^(`{3,}|~{3,})(?:lina:)?mermaid\b[^]*?^\1/gm, "").split("\n").map(plainLine).join("");
  return Math.max(1, Math.ceil(text.replace(/\s/g, "").length / CHARS_PER_MINUTE));
}
