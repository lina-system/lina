import * as fs from "node:fs";
import * as path from "node:path";

function directoryExists(dir: string): boolean {
	const entry = fs.lstatSync(dir, { throwIfNoEntry: false });
	if (!entry) return false;
	if (!entry.isDirectory()) throw new Error("Expected an engine state directory");
	return true;
}

export function prepareState(home: string): string {
	const state = path.join(home, "state");
	if (!directoryExists(state)) fs.mkdirSync(state, { recursive: true });
	const current = path.join(state, "lina-agent-runtime");
	if (directoryExists(current)) return state;

	// The name of the release before, then the fork's: an install that moved `omp` once keeps it beside `lina-engine`.
	const previous = ["lina-engine", "omp"].map(name => path.join(state, name)).find(directoryExists);
	if (!previous) {
		fs.mkdirSync(current, { recursive: true });
		return state;
	}
	try {
		fs.renameSync(previous, current);
	} catch (error) {
		const movedByAnotherSession = directoryExists(current) && !directoryExists(previous);
		if (!movedByAnotherSession) throw error;
	}
	return state;
}
