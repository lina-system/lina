import type { Address, Download, Revision, Version, VersionSource } from "../../../client/src/data/desk-versions";
import type { ReadResult, WriteResult } from "../../../client/src/data/source";

type Saved = Version & { readonly text: string };
const key = ({ repo, path }: Address) => `${repo}/${path}`;
/** What the core writes on every file a run saves: the run's title and its id. */
const RUN_MESSAGE = "녹음 메모 정리 (run 3f2b8c1e-7a44-4d0b-9c55-0a1b2c3d4e5f)";
const refused = <T,>(status: number): WriteResult<T> => ({ ok: false, status, detail: null });

/** Two texts as one hunk of a unified diff, by their longest common run of lines. */
function unified(from: string, to: string): string {
  const a = from.replace(/\n$/, "").split("\n"), b = to.replace(/\n$/, "").split("\n");
  const common = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i -= 1) for (let j = b.length - 1; j >= 0; j -= 1) common[i][j] = a[i] === b[j] ? common[i + 1][j + 1] + 1 : Math.max(common[i + 1][j], common[i][j + 1]);
  const lines: string[] = [];
  for (let i = 0, j = 0; i < a.length || j < b.length;) {
    if (i < a.length && j < b.length && a[i] === b[j]) { lines.push(` ${a[i]}`); i += 1; j += 1; }
    else if (i < a.length && (j === b.length || common[i + 1][j] >= common[i][j + 1])) { lines.push(`-${a[i]}`); i += 1; }
    else { lines.push(`+${b[j]}`); j += 1; }
  }
  return lines.some((line) => line[0] !== " ") ? `--- a\n+++ b\n@@ -1,${a.length} +1,${b.length} @@\n${lines.join("\n")}\n` : "";
}

/**
 * The synthetic Desk's version history, kept in memory. Each file starts with the texts given for it, oldest first,
 * and a save or a restore adds one on top; nothing here is a draft, so an accept is refused.
 */
export class SyntheticVersions implements VersionSource {
  private readonly files = new Map<string, Saved[]>();
  private saves = 0;

  constructor(texts: Readonly<Record<string, readonly string[]>>, private readonly now: () => number) {
    for (const [file, versions] of Object.entries(texts)) {
      this.files.set(file, versions.map((text, index) => ({
        commit: `${file}@${index + 1}`, at: now() - (versions.length - index) * 5400, text,
        ...(index === versions.length - 1 ? { message: "", author: { kind: "person" as const, name: "Owner" } } : { message: RUN_MESSAGE, author: { kind: "agent" as const, name: "LINA" } }),
      })).reverse());
    }
  }

  head(repo: string, path: string): Saved | undefined { return this.files.get(key({ repo, path }))?.[0]; }

  first(repo: string, path: string): Saved | undefined { return this.files.get(key({ repo, path }))?.at(-1); }

  private add(file: Address, text: string): WriteResult<{ commit: string }> {
    const versions = this.files.get(key(file)) ?? [];
    // Like the core, equal bytes make no new version.
    if (versions[0]?.text === text) return { ok: true, data: { commit: versions[0].commit } };
    const commit = `${key(file)}+${this.saves += 1}`;
    versions.unshift({ commit, at: this.now(), message: "", author: { kind: "person", name: "Owner" }, text });
    return { ok: true, data: { commit } };
  }

  async history(file: Address): Promise<ReadResult<{ versions: Version[] }>> {
    const versions = this.files.get(key(file)) ?? [];
    return { kind: "data", at: this.now(), data: { versions: versions.map(({ text: _text, ...version }) => version) } };
  }

  async diff(file: Address, from: string, to: string): Promise<ReadResult<{ diff: string }>> {
    const versions = this.files.get(key(file)) ?? [], before = versions.find((v) => v.commit === from), after = versions.find((v) => v.commit === to);
    if (!before || !after) return { kind: "failed", offline: false, at: this.now() };
    return { kind: "data", at: this.now(), data: { diff: unified(before.text, after.text) } };
  }

  async download(file: Address, commit: string): Promise<Download> {
    const found = this.files.get(key(file))?.find((v) => v.commit === commit);
    return found ? { ok: true, blob: new Blob([found.text]) } : { ok: false, status: 404 };
  }

  async save(file: Address, content: Blob, revision: Revision): Promise<WriteResult<{ commit: string }>> {
    const head = this.head(file.repo, file.path);
    if (!head || revision.kind !== "edit" || revision.etag !== head.commit) return refused(412);
    return this.add(file, await content.text());
  }

  async restore(file: Address & { commit: string }, etag: string): Promise<WriteResult<{ commit: string }>> {
    const versions = this.files.get(key(file)) ?? [], found = versions.find((v) => v.commit === file.commit);
    if (!found || versions[0].commit !== etag) return refused(412);
    return this.add(file, found.text);
  }

  async accept(): Promise<WriteResult<never>> { return refused(403); }
}
