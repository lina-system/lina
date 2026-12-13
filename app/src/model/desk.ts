import type { DeskRepo, DeskTree } from "../api/client";

export type DeskNode = { readonly name: string; readonly path: string; readonly kind: "folder" | "file"; readonly children: readonly DeskNode[] };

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
