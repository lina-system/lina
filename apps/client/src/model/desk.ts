import type { DeskRepo, DeskTree } from "../api/client";

export type DeskNode = { readonly name: string; readonly path: string; readonly children: readonly DeskNode[] } & (
  | { readonly kind: "folder" }
  | { readonly kind: "file"; readonly entry: DeskRepo["entries"][number] }
);
export type DeskSort = { column: "name" | "author" | "date" | "size" | "type"; direction: 1 | -1 };

function sortValue(node: Extract<DeskNode, { kind: "file" }>, column: DeskSort["column"]) {
  switch (column) {
    case "name": return node.name;
    case "author": return node.entry.changed_by?.name ?? "";
    case "date": return node.entry.changed_at;
    case "size": return node.entry.size ?? -1;
    case "type": return kindLabel(node.name) ?? "";
  }
}

const compareNames = (a: string, b: string) => a.localeCompare(b, "ko", { numeric: true });

export function deskNodes(repo: DeskRepo, sort: DeskSort = { column: "name", direction: 1 }): DeskNode[] {
  const children = new Map<string, DeskNode[]>([["", []]]);
  for (const entry of repo.entries) if (entry.kind === "folder") children.set(entry.path, []);
  for (const entry of repo.entries) {
    const cut = entry.path.lastIndexOf("/");
    const base = { name: entry.goal?.title ?? entry.path.slice(cut + 1), path: entry.path, children: children.get(entry.path) ?? [] };
    const node: DeskNode = entry.kind === "file" ? { ...base, kind: "file", entry } : { ...base, kind: "folder" };
    children.get(cut < 0 ? "" : entry.path.slice(0, cut))?.push(node);
  }
  for (const list of children.values()) list.sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "folder" ? -1 : 1;
    if (a.kind === "folder" || b.kind === "folder") return (sort.column === "name" ? sort.direction : 1) * compareNames(a.name, b.name);
    const x = sortValue(a, sort.column), y = sortValue(b, sort.column);
    return sort.direction * (typeof x === "number" && typeof y === "number" ? x - y : compareNames(String(x), String(y)));
  });
  return children.get("")!;
}

export const folderKey = (repo: string, path: string) => `${repo}/${path}`;
export const areaKey = (area: string) => `area:${area}`;
export const repoKey = (repo: string) => `repo:${repo}`;

export function deskAncestors(tree: DeskTree, repo: string, path: string): string[] | null {
  const parts = path.split("/"), folders = parts.slice(0, -1).map((_, i) => folderKey(repo, parts.slice(0, i + 1).join("/")));
  const holds = (r: DeskRepo) => r.repo === repo && r.entries.some((e) => e.kind === "file" && e.path === path);
  if (holds(tree.inbox)) return folders;
  const area = tree.areas.find((a) => a.repos.some(holds));
  if (!area) return null;
  const own = area.repos.length === 1 && area.repos[0].repo === area.area;
  return [areaKey(area.area), ...(own ? [] : [repoKey(repo)]), ...folders];
}

const POINTER = /^lina-large-file 1\nsha256 [0-9a-f]{64}\nsize (\d+)\n$/;

export function pointerSize(bytes: Uint8Array): number | null {
  if (bytes.length > 128) return null;
  const pointer = POINTER.exec(new TextDecoder().decode(bytes));
  return pointer ? Number(pointer[1]) : null;
}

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

export function kindLabel(name: string): string | null {
  const dot = name.lastIndexOf(".");
  return dot > 0 && dot < name.length - 1 ? name.slice(dot + 1).toUpperCase() : null;
}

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

export function previewOf(name: string): Preview | null {
  return PREVIEWS.get(kindLabel(name)?.toLowerCase() ?? "") ?? null;
}
