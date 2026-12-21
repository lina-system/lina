const RED_STYLE = "fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834";
const ORANGE_STYLE = "fill:#fff3e6,stroke:#e8730c,stroke-width:2.5px,color:#b85a06";

export const TLA_MARK_STYLES: Readonly<Record<string, string>> = {
  breaks: RED_STYLE,
  mayBreak: ORANGE_STYLE,
};

export const LEAN_CLASS_STYLES: Readonly<Record<string, string>> = {
  target: "fill:#e8f2ff,stroke:#1680f3,stroke-width:2.5px,color:#0d4ea6",
  goalRoot: "fill:#e8f2ff,stroke:#1680f3,stroke-width:2px,color:#0d4ea6",
  subRoot: "fill:#eef2ff,stroke:#6366f1,stroke-width:2px,color:#3730a3",
  termRoot: "fill:#f0fdfa,stroke:#0d9488,stroke-width:2px,color:#115e59",
  closed: "fill:#e9f7ef,stroke:#229954,stroke-width:1.5px,color:#145a32",
  sorry: RED_STYLE, error: RED_STYLE, native: RED_STYLE,
  open: ORANGE_STYLE, axiom: ORANGE_STYLE, restsOn: ORANGE_STYLE,
  doubtPath: "stroke:#e72e3b,stroke-width:2.5px",
  folded: "fill:#f3ecff,stroke:#8b5cf6,stroke-width:1.5px,color:#5b21b6",
  stub: "fill:#f4f4f5,stroke:#71717a,stroke-width:1.5px,stroke-dasharray:5 3,color:#52525b",
  note: "fill:#fafafa,stroke:#d4d4d8,stroke-width:1px,color:#52525b",
};

export const mermaidTitle = (title: string | undefined): string[] =>
  title ? ["---", `title: ${JSON.stringify(title)}`, "---"] : [];

export const emitClassDefs = (
  lines: string[],
  styles: Readonly<Record<string, string>>,
  used: ReadonlySet<string>,
  assigns: readonly string[],
): void => {
  for (const cls of Object.keys(styles)) if (used.has(cls)) lines.push(`  classDef ${cls} ${styles[cls]}`);
  lines.push(...assigns);
};

export function forEachCodePoint(text: string, fn: (code: number, width: number, raw: string, index: number) => void): void {
  for (let i = 0; i < text.length;) {
    let n = text.charCodeAt(i), width = 1;
    if (n >= 0xd800 && n <= 0xdfff) {
      const low = text.charCodeAt(i + 1);
      if (n <= 0xdbff && low >= 0xdc00 && low <= 0xdfff) { n = 0x10000 + ((n - 0xd800) << 10) + (low - 0xdc00); width = 2; }
      else n = 0xfffd;
    }
    fn(n, width, text.slice(i, i + width), i);
    i += width;
  }
}

export const guardMermaidKeywords = (s: string, dirPattern: RegExp): string =>
  s.replace(dirPattern, "$1#32;").replace(/C4(?=Container|Component|Dynamic|Deployment)/g, "C#52;");
