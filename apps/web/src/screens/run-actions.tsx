import type { VNode } from "preact";
import type { Run, TaskItem } from "../../../client/src/api/client";
import { latestRun } from "../../../client/src/model/items";
import { BranchAction } from "./run-branch";
import { PREVIEW_ACTION } from "./run-preview";

export interface RunActionProps { readonly item: TaskItem; readonly run: Run; }

/** One action on a task's latest run. Its View draws its own box, or returns null when it has nothing to offer. */
export interface RunAction { readonly key: string; View(props: RunActionProps): VNode | null; }

const RUN_ACTIONS: readonly RunAction[] = [{ key: "branch", View: BranchAction }, PREVIEW_ACTION];

/** The actions on a task's latest run, in order; nothing is drawn around them, so no action leaves no trace. */
export function RunActions({ item }: { item: TaskItem }) {
  const run = latestRun(item);
  return run ? <>{RUN_ACTIONS.map(({ key, View }) => <View key={key} item={item} run={run} />)}</> : null;
}
