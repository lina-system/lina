export function plainText(text: string): string {
  return text
    .split("\n")
    .map((line) => line.replace(/\*+|~~/g, "").replace(/__(\S(?:.*?\S)?)__/g, "$1").replace(/^[_\s]+$/, "").trim())
    .filter(Boolean)
    .join("\n");
}
