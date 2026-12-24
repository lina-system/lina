// The text formats a model reads: Playwright's AI aria snapshot lines, cut and filtered. Reference solutions parse
// these with regexes, so the shapes here are part of the contract.

/** Text longer than this is cut in a snapshot line; `read_text` returns it in full. */
export const CUT_AT = 200;

const INTERACTIVE = new Set([
  "button", "link", "textbox", "searchbox", "checkbox", "radio", "combobox", "listbox", "option",
  "menuitem", "menuitemcheckbox", "menuitemradio", "tab", "slider", "spinbutton", "switch", "treeitem",
]);

export const isRef = (value: string) => /^(g\d+)?(f\d+)?e\d+$/.test(value);

const roleOf = (line: string) => /^\s*- ([a-z]+)/.exec(line)?.[1] ?? "";

export const interactiveOnly = (lines: string[]) => lines.filter((l) => INTERACTIVE.has(roleOf(l))).map((l) => l.trimStart());

/** Cuts text past `CUT_AT` characters and names the ref that `read_text` takes for the full text: the line's own
 * ref, or that of the closest element above it. */
export function cutLongText(lines: string[]): string[] {
  const refs: Array<{ indent: number; ref: string }> = [];
  return lines.map((line) => {
    const indent = line.length - line.trimStart().length;
    while (refs.length && refs.at(-1)!.indent >= indent) refs.pop();
    const own = /\[ref=([a-z0-9]+)\]/.exec(line)?.[1];
    if (own) refs.push({ indent, ref: own });
    const colon = line.search(/: (?=\S)/);
    const content = colon >= 0 ? line.slice(colon + 2) : "";
    if (content.length <= CUT_AT) return line;
    const ref = own ?? refs.at(-1)?.ref ?? "?";
    return `${line.slice(0, colon + 2)}${content.slice(0, CUT_AT)}... [cut ${content.length - CUT_AT} more characters, readText ${ref}]`;
  });
}

/** The lines that changed between two snapshots of the same tab and scope, removals first. */
export function diffLines(header: string, previous: string[], lines: string[]): string {
  const before = new Set(previous);
  const after = new Set(lines);
  const removed = previous.filter((l) => !after.has(l)).map((l) => `- ${l.trimStart()}`);
  const added = lines.filter((l) => !before.has(l)).map((l) => `+ ${l.trimStart()}`);
  return [`${header} diff: ${added.length} added, ${removed.length} removed`, ...removed, ...added].join("\n");
}
