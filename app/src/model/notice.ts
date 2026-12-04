import type { Notice } from "../api/client";
import { SECRET_WRITE, W } from "../words";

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
