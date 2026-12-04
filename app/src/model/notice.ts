import type { Notice } from "../api/client";
import { SECRET_WRITE, W } from "../words";

export function compareNotices(a: Notice, b: Notice): number {
  return b.at - a.at || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0);
}

/** The core's `before` page: older than the cursor in that same order. */
export function olderThan(notice: Notice, cursor: Notice): boolean {
  return notice.at < cursor.at || (notice.at === cursor.at && notice.id < cursor.id);
}

/** One page folded into the list already shown. The page wins for an id both hold, and the result stays newest first. */
export function mergeNotices(shown: readonly Notice[], page: readonly Notice[]): Notice[] {
  const byId = new Map<string, Notice>();
  for (const notice of shown) byId.set(notice.id, notice);
  for (const notice of page) byId.set(notice.id, notice);
  return [...byId.values()].sort(compareNotices);
}

/**
 * A notice's one line, on its bell row and in its notification alike: the agent's sentence, else (a core event's
 * sentence not come, or never coming) its kind and data.
 */
export function noticeLine(notice: Notice): string {
  if (notice.sentence) return notice.sentence;
  const data = notice.data ?? {};
  if (notice.kind === "secret_write") return [SECRET_WRITE[String(data.action)] ?? SECRET_WRITE.change, data.title].filter(Boolean).join(" · ");
  if (notice.kind === "tool_failing") {
    const tools = Array.isArray(data.tools) ? data.tools.map((each: { tool?: unknown }) => String(each.tool)) : [];
    return [data.machine, W.runnerFailing(tools.join(", "))].filter(Boolean).join(" · ");
  }
  return "";
}
