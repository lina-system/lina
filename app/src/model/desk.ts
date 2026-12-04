import type { DeskRepo } from "../api/client";

/** One folder or file of a Desk repository, with what lies under it, folders first, each in name order. */
export type DeskNode = { readonly name: string; readonly path: string; readonly kind: "folder" | "file"; readonly children: readonly DeskNode[] };

/** The repository's flat entries (path order) as the nodes at its root; a goal's folder is named by the goal's title (lina-app#439). */
export function deskNodes(repo: DeskRepo): DeskNode[] {
  const children = new Map<string, DeskNode[]>([["", []]]);
  for (const entry of repo.entries) if (entry.kind === "folder") children.set(entry.path, []);
  for (const entry of repo.entries) {
    const cut = entry.path.lastIndexOf("/");
    const node = { name: entry.goal?.title ?? entry.path.slice(cut + 1), path: entry.path, kind: entry.kind, children: children.get(entry.path) ?? [] };
    children.get(cut < 0 ? "" : entry.path.slice(0, cut))?.push(node);
  }
  for (const list of children.values()) list.sort((a, b) => Number(a.kind === "file") - Number(b.kind === "file") || a.name.localeCompare(b.name));
  return children.get("")!;
}

/** The three lines the core writes in place of a large file (lina#1578); any other bytes are the file itself. */
const POINTER = /^lina-large-file 1\nsha256 [0-9a-f]{64}\nsize (\d+)\n$/;

/** The size a pointer names, or null when the bytes are not a pointer. */
export function pointerSize(bytes: Uint8Array): number | null {
  if (bytes.length > 128) return null;
  const pointer = POINTER.exec(new TextDecoder().decode(bytes));
  return pointer ? Number(pointer[1]) : null;
}

/** A size in the largest unit that keeps it at 1 or more: 734003200 is 700 MB. */
export function sizeLabel(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit && value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

/** A file's kind, by its extension: `PDF` for `quote.pdf`; none without one. */
export function kindLabel(name: string): string | null {
  const dot = name.lastIndexOf(".");
  return dot > 0 && dot < name.length - 1 ? name.slice(dot + 1).toUpperCase() : null;
}

/** How a Desk file opens in place (lina-app#79, #392). */
export type Preview = "text" | "markdown" | "image" | "pdf" | "audio" | "video" | "document" | "sheet" | "slides";

const EXTENSIONS: Readonly<Record<Preview, string>> = {
  text: "txt log csv tsv json yaml yml toml xml ini conf sh py js ts tsx rs go sql html css",
  markdown: "md markdown",
  image: "png jpg jpeg gif webp svg avif bmp",
  pdf: "pdf",
  audio: "mp3 wav m4a aac ogg oga opus flac weba",
  video: "mp4 m4v mov webm ogv",
  document: "docx",
  sheet: "xlsx",
  slides: "pptx",
};

const PREVIEWS: ReadonlyMap<string, Preview> = new Map(Object.entries(EXTENSIONS).flatMap(([preview, list]) => list.split(" ").map((extension) => [extension, preview as Preview])));

/** A file's preview, by its extension; null shows its name, size and kind only. */
export function previewOf(name: string): Preview | null {
  return PREVIEWS.get(kindLabel(name)?.toLowerCase() ?? "") ?? null;
}
