import { GROUPS, type GroupKey, type GroupResult, type Report, type Tally, type TaskResult, type Tokens } from "./model.ts";

const groupOrder = (key: GroupKey) => GROUPS[key].number;

/** Suite order: group number, then task id. */
export const bySuiteOrder = (x: { group: GroupKey; id: string }, y: { group: GroupKey; id: string }) =>
  groupOrder(x.group) - groupOrder(y.group) || x.id.localeCompare(y.id);

function tally(results: TaskResult[]): Tally {
  const passed = results.filter((r) => r.status === "pass").length;
  const failed = results.length - passed;
  return { status: failed === 0 && results.length > 0 ? "pass" : "fail", tasks: results.length, passed, failed };
}

/** Sums tokens, or null when no task called a model. */
function sumTokens(results: TaskResult[]): Tokens | null {
  const called = results.flatMap((r) => (r.modelTokens ? [r.modelTokens] : []));
  if (called.length === 0) return null;
  return called.reduce((sum, t) => ({ input: sum.input + t.input, output: sum.output + t.output }), { input: 0, output: 0 });
}

/** The report for a set of task results: per task, per group and in total. A group with no task fails. */
export function score(results: TaskResult[], run: Pick<Report, "target" | "seed" | "startedAt" | "wallMs" | "order">): Report {
  const tasks = [...results].sort(bySuiteOrder);
  const groups: GroupResult[] = (Object.keys(GROUPS) as GroupKey[])
    .filter((key) => tasks.some((t) => t.group === key))
    .sort((x, y) => groupOrder(x) - groupOrder(y))
    .map((key) => {
      const members = tasks.filter((r) => r.group === key);
      const t = tally(members);
      return {
        key,
        number: GROUPS[key].number,
        title: GROUPS[key].title,
        ...t,
        steps: members.reduce((n, r) => n + r.steps, 0),
        modelTokens: sumTokens(members),
        gapIssues: t.status === "fail" ? [...GROUPS[key].gapIssues] : [],
      };
    });
  return {
    suite: "lina-browser-suite",
    version: 1,
    ...run,
    total: { ...tally(tasks), steps: tasks.reduce((n, t) => n + t.steps, 0), modelTokens: sumTokens(tasks) },
    groups,
    tasks,
  };
}
