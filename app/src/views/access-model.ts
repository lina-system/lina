// lina#25 against the #26 contract v0.7 (proposed): the owner allows an agent one Desk file at a time, to read or to
// edit, and takes it back. The app sends one call per file the person chose and then reads each file's access again,
// so what the screen reports is what the core holds: a file the call reached but whose answer was lost, a refusal in
// the middle, or a file another device changed meanwhile is told apart, and nothing beyond the chosen files and agent
// is ever written. A view's definition is never among the files: the view's agent alone may read it.
import type { DeskRef } from "./view-model";

export type AccessCan = "read" | "edit";
export interface Allowed { readonly agent: string; readonly can: AccessCan; readonly by: "owner" | "core"; readonly granted_at: number }
export type AccessRefusal = "not_owner_device" | "unknown_repo" | "unknown_file" | "unknown_agent" | "invalid_access" | "failed";
export type AccessRead = { readonly ok: true; readonly agents: readonly Allowed[] } | { readonly ok: false; readonly code: AccessRefusal };
export type AccessWrite = { readonly ok: true } | { readonly ok: false; readonly code: AccessRefusal };
export interface AccessIO {
  access(file: DeskRef): Promise<AccessRead>;
  allow(file: DeskRef, agent: string, can: AccessCan): Promise<AccessWrite>;
  revoke(file: DeskRef, agent: string): Promise<AccessWrite>;
}

/** What the person asked for one agent: an allowance, or none (taken back). */
export interface Want { readonly agent: string; readonly can: AccessCan | null }
/** One chosen file after the calls: what the core holds for the agent now, read back after the write. */
export type Outcome =
  | { readonly kind: "applied" }
  | { readonly kind: "already" }
  | { readonly kind: "refused"; readonly code: AccessRefusal }
  | { readonly kind: "unknown" };
export interface FileResult { readonly file: DeskRef; readonly sent: boolean; readonly now: AccessCan | null | undefined; readonly outcome: Outcome }

export const canOf = (read: AccessRead, agent: string): AccessCan | null | undefined => (read.ok ? read.agents.find((a) => a.agent === agent)?.can ?? null : undefined);

/** Each chosen file in turn: read, write only when it differs, read again. A lost or refused call is judged by the
 *  second read alone, so a call that did reach the core shows as applied, and one that did not shows as not. */
export async function applyAccess(io: AccessIO, files: readonly DeskRef[], want: Want): Promise<readonly FileResult[]> {
  const results: FileResult[] = [];
  for (const file of files) {
    const before = canOf(await io.access(file).catch(() => ({ ok: false, code: "failed" }) as const), want.agent);
    if (before === undefined) { results.push({ file, sent: false, now: undefined, outcome: { kind: "unknown" } }); continue; }
    if (before === want.can) { results.push({ file, sent: false, now: before, outcome: { kind: "already" } }); continue; }
    const wrote: AccessWrite = await (want.can === null ? io.revoke(file, want.agent) : io.allow(file, want.agent, want.can)).catch(() => ({ ok: false, code: "failed" }) as const);
    const now = canOf(await io.access(file).catch(() => ({ ok: false, code: "failed" }) as const), want.agent);
    const outcome: Outcome = now === undefined ? { kind: "unknown" } : now === want.can ? { kind: "applied" } : { kind: "refused", code: wrote.ok ? "failed" : wrote.code };
    results.push({ file, sent: true, now, outcome });
  }
  return results;
}

/** All of it, part of it, or none of it: never "done" while one chosen file does not hold what was asked. */
export function summary(results: readonly FileResult[]): "all" | "some" | "none" {
  const held = results.filter((r) => r.outcome.kind === "applied" || r.outcome.kind === "already").length;
  return held === results.length ? "all" : held === 0 ? "none" : "some";
}
