import { BOARD_BASE, deskFilePath } from "../api/client";
import type { components } from "../api/goals.generated";
import type { components as Platform } from "../api/platform.generated";
import type { ReadResult, WriteResult } from "./source";

type Schema = components["schemas"];
export type Address = Schema["DeskAccept"];
export type Lookup = Schema["ArtifactLookup"];
export type Version = Schema["DeskVersion"];
type Commit = Schema["DeskCommit"];
export type Revision = { kind: "create" } | { kind: "edit"; etag: string };
export type Download = { ok: true; blob: Blob } | { ok: false; status: number };

export interface VersionSource {
  history(file: Address): Promise<ReadResult<Schema["DeskHistory"]>>;
  diff(file: Address, from: string, to: string): Promise<ReadResult<Schema["DeskDiff"]>>;
  download(file: Address, commit: string): Promise<Download>;
  save(file: Address, content: Blob, revision: Revision): Promise<WriteResult<Commit>>;
  restore(file: Schema["DeskRestore"], etag: string): Promise<WriteResult<Commit>>;
  accept(file: Address): Promise<WriteResult<Lookup>>;
}

const base = `${BOARD_BASE}/desk`;
/** What a core from before it published its threshold takes. */
const olderCoreThreshold = 8 * 1024 * 1024;
const failed = (status: number): WriteResult<never> => ({ ok: false, status, detail: null });

export function versionSource(
  read: <T>(url: string) => Promise<ReadResult<T>>,
  post: <T>(url: string, body: unknown, options?: { ifMatch: string }) => Promise<WriteResult<T>>,
  request: typeof fetch,
  authorize: (headers: Record<string, string>) => Record<string, string> | null,
): VersionSource {
  async function save({ repo, path }: Address, content: Blob, revision: Revision): Promise<WriteResult<Commit>> {
    const condition: Record<string, string> = revision.kind === "create" ? { "If-None-Match": "*" } : { "If-Match": revision.etag };
    async function send(url: string, method: "PUT" | "POST", body: Blob | string) {
      const headers = authorize({ ...condition, "Content-Type": method === "PUT" ? "application/octet-stream" : "application/json" });
      if (!headers) return new Response(null, { status: 401 });
      return request(url, { method, headers, body, credentials: "same-origin", redirect: "error" });
    }
    try {
      const headers = authorize({});
      if (!headers) return failed(401);
      const published = await request(`${BOARD_BASE}/large-files`, { headers, credentials: "same-origin", redirect: "error" });
      if (!published.ok && published.status !== 404) return failed(published.status);
      const threshold = published.ok ? ((await published.json()) as Platform["schemas"]["LargeFileThreshold"]).pointer_threshold : olderCoreThreshold;
      let response: Response | undefined;
      if (content.size > threshold) {
        const hash = await crypto.subtle.digest("SHA-256", await content.arrayBuffer());
        const sha256 = Array.from(new Uint8Array(hash), (byte) => byte.toString(16).padStart(2, "0")).join("");
        const ask = () => send(`${base}/large-file?${new URLSearchParams({ repo, path })}`, "POST", JSON.stringify({ sha256, size: content.size }));
        response = await ask();
        if (response.status === 202) {
          const upload: Schema["Upload"] = await response.json();
          const put = await request(upload.url, { method: "PUT", headers: upload.headers, body: content, credentials: "omit", redirect: "error" });
          if (!put.ok) return failed(put.status);
          response = await ask();
        } else if (response.status === 503 && (await response.json()).error?.code === "large_files_off") response = undefined;
      }
      response ??= await send(deskFilePath(repo, path), "PUT", content);
      if (response.status !== 200) return failed(response.status);
      const data: Commit = await response.json();
      return typeof data.commit === "string" ? { ok: true, data } : failed(0);
    } catch { return failed(0); }
  }
  async function download({ repo, path }: Address, commit: string): Promise<Download> {
    const headers = authorize({});
    if (!headers) return { ok: false, status: 401 };
    try {
      let response = await request(deskFilePath(repo, path, commit), { headers, credentials: "same-origin", redirect: "error" });
      if (response.ok && (response.headers.get("Content-Type") ?? "").startsWith("application/vnd.lina.large-file+json")) {
        const { url } = await response.json();
        if (typeof url !== "string" || !url.trim()) return { ok: false, status: 0 };
        response = await request(url, { credentials: "omit", redirect: "error" });
      }
      return response.ok ? { ok: true, blob: await response.blob() } : { ok: false, status: response.status };
    } catch { return { ok: false, status: 0 }; }
  }
  return {
    history: ({ repo, path }) => read(`${base}/history?${new URLSearchParams({ repo, path })}`),
    diff: ({ repo, path }, from, to) => read(`${base}/diff?${new URLSearchParams({ repo, path, from, to })}`),
    restore: (file, ifMatch) => post(`${base}/restore`, file, { ifMatch }),
    accept: (file) => post(`${base}/accept`, file),
    download,
    save,
  };
}
