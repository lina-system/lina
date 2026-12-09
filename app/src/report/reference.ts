const REFERENCE = /^\[\[report:(rep_[0-9a-f]{12})\|([^|\s]+)\|(.+?)\]\][ \t]*$/;

export interface ReportReference {
  readonly id: string;
  readonly page: string;
  readonly summary: string;
}

export type MessagePart = { readonly kind: "text"; readonly text: string } | { readonly kind: "report"; readonly reference: ReportReference };

export function messageParts(text: string): MessagePart[] {
  const parts: MessagePart[] = [];
  let run: string[] = [];
  const flush = () => {
    if (run.join("").trim()) parts.push({ kind: "text", text: run.join("\n") });
    run = [];
  };
  for (const line of text.split("\n")) {
    const match = REFERENCE.exec(line);
    if (!match) {
      run.push(line);
      continue;
    }
    flush();
    parts.push({ kind: "report", reference: { id: match[1], page: match[2], summary: match[3] } });
  }
  flush();
  return parts;
}

export function referencesAsSummaries(text: string): string {
  return messageParts(text)
    .map((part) => (part.kind === "text" ? part.text : part.reference.summary))
    .join("\n");
}

export function reportOfPage(address: string): string | null {
  let path: string;
  try {
    path = new URL(address, "http://report.invalid").pathname;
  } catch {
    return null;
  }
  return /\/reports\/(rep_[0-9a-f]{12})\/page\/?$/.exec(path)?.[1] ?? null;
}
