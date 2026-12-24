import type { Routes } from "../api/client";

export type UsageSums = Routes["agentUsage"]["total"];
export type UsagePeriod = "today" | "week" | "month";
type Purpose = Routes["agentUsage"]["purposes"][number]["purpose"];

const USES = ["goal", "chat", "helpers", "summary", "memory", "embedding", "other"] as const;
export type UsageUse = (typeof USES)[number];
const USE_OF: Readonly<Record<Purpose, UsageUse>> = {
  goal_turn: "goal", worker: "goal",
  turn: "chat",
  subagent: "helpers", judge: "helpers", comparison: "helpers",
  summary: "summary",
  extraction: "memory", promotion: "memory", consolidation: "memory", person: "memory",
  index: "embedding", search: "embedding", probe: "embedding",
  sentence: "other", ask: "other", intake: "other", learning_review: "other", self: "other",
};

export interface UseRow { readonly use: UsageUse; readonly tokens: number; readonly unmeasured: number; readonly failed: number; readonly share: number | null; }

/** One row per use with any call in the period, most tokens first. The core also sends purposes its contract does not list; they count as other, so the rows always add up to the total. */
export function usesOf({ purposes }: Pick<Routes["agentUsage"], "purposes">, period: UsagePeriod): UseRow[] {
  const total = purposes.reduce((sum, row) => sum + row[period], 0);
  return USES.map((use) => {
    const own = purposes.filter(({ purpose }) => (Object.hasOwn(USE_OF, purpose) ? USE_OF[purpose] : "other") === use), sum = (of: (row: UsageSums) => number) => own.reduce((all, row) => all + of(row), 0), tokens = sum((row) => row[period]);
    return { use, tokens, unmeasured: sum((row) => row.unmeasured[period]), failed: sum((row) => row.failed[period]), share: total ? (tokens / total) * 100 : null };
  }).filter(({ tokens, unmeasured, failed }) => tokens || unmeasured || failed).sort((a, b) => b.tokens - a.tokens);
}
