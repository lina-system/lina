/**
 * A host's say over the files a search found matches in. A search is approved for the folder it walks and then
 * reads every file below it, so a host whose read rules are per file names here the files whose matches stay out
 * of the result.
 */

/** The call a search runs as, and each file it found matches in with how many. */
export interface SearchGateRequest {
	tool: string;
	call: string;
	input: unknown;
	files: ReadonlyMap<string, number>;
}

export interface SearchGateAnswer {
	/** The files, as the request named them, whose matches are left out. */
	refused: ReadonlySet<string>;
	/** What the result says of the matches left out. */
	note?: string;
}

export type SearchGate = (request: SearchGateRequest) => Promise<SearchGateAnswer>;

const OPEN: SearchGateAnswer = { refused: new Set() };

let searchGate: SearchGate | undefined;

/** Sets the gate every search of this process asks; none leaves a search's result as the tool found it. */
export function setSearchGate(gate: SearchGate | undefined): void {
	searchGate = gate;
}

/** The gate's answer on the files of one search; a search that found none asks nothing. */
export async function gateSearchFiles(request: SearchGateRequest): Promise<SearchGateAnswer> {
	if (!searchGate || request.files.size === 0) return OPEN;
	return searchGate(request);
}
