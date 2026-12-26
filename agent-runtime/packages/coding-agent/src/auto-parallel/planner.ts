/**
 * Splits a user request into subtasks that can run concurrently, for `task.autoParallel`.
 */

export interface NativeJudgmentDeps {
	settings: unknown;
	registry: unknown;
	sessionModel: unknown;
	[key: string]: unknown;
}

/** How a request splits; item indices are 0-based into {@link ParallelPlan.items}. */
export interface ParallelPlan {
	/** The request's items in order, cleaned and bounded as the judge saw them. */
	items: string[];
	/** Items every subtask needs and none owns: background, goals, lead-ins of a list. */
	context: number[];
	/** Follow-ups over the whole request that run after every subtask: checks, commits, changelog. */
	wrapup: number[];
	/** Task items partitioned into subtasks that can run concurrently, ordered by their first item. */
	subtasks: number[][];
}

/** Splits `request` into concurrent subtasks with the native judge (currently disabled). */
export async function planParallel(_request: string, _deps: NativeJudgmentDeps): Promise<ParallelPlan | undefined> {
	return undefined;
}
