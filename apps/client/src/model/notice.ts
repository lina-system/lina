import type { Notice } from "../api/client";
import { SECRET_WRITE, SEP, W } from "../words";

export function compareNotices(a: Notice, b: Notice): number {
  return b.at - a.at || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0);
}

export function olderThan(notice: Notice, cursor: Notice): boolean {
  return notice.at < cursor.at || (notice.at === cursor.at && notice.id < cursor.id);
}

export function mergeNotices(shown: readonly Notice[], page: readonly Notice[]): Notice[] {
  const byId = new Map<string, Notice>();
  for (const notice of shown) byId.set(notice.id, notice);
  for (const notice of page) byId.set(notice.id, notice);
  return [...byId.values()].sort(compareNotices);
}

/** What happened, the machine it happened on and, when the core sent no sentence, the thing it happened to. */
export function noticeParts(notice: Notice): { what: string; object: string; machine: string } {
  const data = notice.data ?? {}, machine = String(data.machine ?? "");
  if (notice.sentence) return { what: notice.sentence, object: "", machine };
  if (notice.kind === "secret_write") return { what: SECRET_WRITE[String(data.action)] ?? SECRET_WRITE.change, object: String(data.title ?? ""), machine };
  if (notice.kind === "tool_failing") {
    const tools = Array.isArray(data.tools) ? data.tools.map((each: { tool?: unknown }) => String(each.tool)) : [];
    return { what: W.toolFailing(tools.join(", ")), object: "", machine };
  }
  return { what: "", object: "", machine };
}

export function noticeLine(notice: Notice): string {
  const { what, object, machine } = noticeParts(notice);
  return notice.sentence || [machine, what, object].filter(Boolean).join(SEP);
}
