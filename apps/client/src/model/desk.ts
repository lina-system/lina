import type { DeskRepo, DeskTree } from "../api/client";
import { say } from "../language";
import { SEP, W } from "../words";

export const DESK_WORD = say("DESK_WORD", {
  upload: "파일 올리기", exists: "같은 이름의 파일 있음", empty: "비어 있음", code: "코드",
  folders: (n: number) => `폴더 ${n}개`, files: (n: number) => `파일 ${n}개`, kinds: (kind: string, n: number) => `${kind} ${n}개`,
  current: "현재 판", comparing: "비교 중", editing: "편집 중", history: "판 기록", restore: "복원", before: "변경 전", after: "변경 후",
  clear: "필터 지우기", get: "내려받기", openOut: "새 창에서 열기", changedAt: (at: string) => `${at} 수정`,
});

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

/** What a folder holds directly, as its row says it. */
export function holdsLabel(nodes: readonly Pick<DeskNode, "kind">[]): string {
  const folders = nodes.filter((node) => node.kind === "folder").length, files = nodes.length - folders;
  return [folders && DESK_WORD.folders(folders), files && DESK_WORD.files(files)].filter(Boolean).join(SEP) || DESK_WORD.empty;
}

export const deskEntries = (tree: DeskTree | undefined, repo: string) =>
  [tree?.inbox, ...(tree?.areas ?? []).flatMap((area) => area.repos)].find((held) => held?.repo === repo)?.entries;

/** The folders above a file by the names the Desk shows: the inbox by its word and a goal's folder by its title. */
export function deskPlace(tree: DeskTree | undefined, repo: string, path: string): string[] {
  const entries = deskEntries(tree, repo);
  const folders = path.split("/").slice(0, -1);
  return [tree?.inbox.repo === repo ? W.deskInbox : repo, ...folders.map((name, i) => {
    const at = folders.slice(0, i + 1).join("/");
    return entries?.find((entry) => entry.kind === "folder" && entry.path === at)?.goal?.title ?? name;
  })];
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

/** A file's extension. Words after a dot that no extension could be stay part of the name. */
export function kindLabel(name: string): string | null {
  return /[^/]\.([\w+-]{1,16})$/.exec(name)?.[1].toUpperCase() ?? null;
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
