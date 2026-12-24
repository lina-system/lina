/**
 * The files the host judged for each running tool call. A tool that opens a file compares what it is about to open with
 * what was judged, and refuses anything else.
 *
 * The check and the opening are two steps, so a change made by a running command between them is not covered.
 */
import * as fs from "node:fs";
import * as path from "node:path";
import { approvalCacheKeysForPath } from "./approval-cache";
import { approvalTreeSearchFolderKey } from "./approval-targets";
import { ToolError } from "./tool-errors";

export interface JudgedCall {
	readonly targets: ReadonlySet<string>;
	/** Those of {@link targets} that were judged with everything below them, each with a separator at its end. */
	readonly trees: readonly string[];
	/** The call's targets as its paths lead now. */
	readonly current: () => readonly string[];
}

interface JudgedSession {
	getAgentId?: () => string | null;
}

const calls = new Map<string, JudgedCall>();

const callKey = (agent: string, call: string) => `${agent}\0${call}`;

/** The path of a target: a folder an earlier command made was judged as a missing file, without the marks of a folder. */
function bare(target: string): string {
	const folder = approvalTreeSearchFolderKey(target) ?? target;
	return folder.length > 1 && folder.endsWith(path.sep) ? folder.slice(0, -path.sep.length) : folder;
}

/** Remembers what `call` of `agent` is judged by until {@link releaseJudged}, and returns it. */
export function holdJudged(agent: string, call: string, current: () => readonly string[]): readonly string[] {
	const targets = current();
	const trees = targets.flatMap(target => {
		const folder = approvalTreeSearchFolderKey(target);
		return folder === undefined ? [] : [folder.endsWith(path.sep) ? folder : folder + path.sep];
	});
	calls.set(callKey(agent, call), { targets: new Set(targets.map(bare)), trees, current });
	return targets;
}

export function releaseJudged(agent: string, call: string): void {
	calls.delete(callKey(agent, call));
}

function refuse(): never {
	throw new ToolError(
		"Not done: this path leads to another file than when the call was checked. Repeat the call in your next message with the plain path.",
	);
}

/** Whether `file` or a folder above it is a link that leads nowhere: opening it could make the file it names. */
function leadsNowhere(file: string): boolean {
	for (let current = file; ; current = path.dirname(current)) {
		if (fs.existsSync(current)) return false;
		if (fs.lstatSync(current, { throwIfNoEntry: false })?.isSymbolicLink()) return true;
	}
}

/**
 * What `call` was judged by, or `undefined` when no host judged it. A tool takes it before its first wait: a call that
 * is stopped is released while its work may still run.
 */
export function judgedCall(session: JudgedSession, call: string): JudgedCall | undefined {
	return calls.get(callKey(session.getAgentId?.() ?? "", call));
}

/** After the call's waits, before it looks at any file: every path it names still leads where it was judged. */
export function assertTargetsJudged(judged: JudgedCall | undefined): void {
	if (judged && !judged.current().every(target => judged.targets.has(bare(target)))) refuse();
}

/** Right before `file` is opened for writing: it is one of the files the call was judged by. */
export function assertOpenedJudged(judged: JudgedCall | undefined, file: string): void {
	if (!judged) return;
	// Which reading of a `..` behind a link is written to depends on the version of Bun, so neither may lead nowhere.
	if (leadsNowhere(file) || leadsNowhere(path.resolve(file))) refuse();
	if (!approvalCacheKeysForPath(file).every(key => judged.targets.has(key))) refuse();
}

/**
 * Right before `file` is deleted, also as the source of a move: it is no link. The call was judged by the file a link
 * leads to, but the link itself would go.
 */
export function assertRemovedJudged(judged: JudgedCall | undefined, file: string): void {
	if (!judged || !fs.lstatSync(file, { throwIfNoEntry: false })?.isSymbolicLink()) return;
	throw new ToolError("Not done: this path is a link, and an edit neither deletes nor moves a link here.");
}

/**
 * Right before a search opens `roots`: each file or folder on this machine is one the call was judged by, or lies below
 * a folder judged with all of its files. The list of roots is parsed once for the judgement and once for the search;
 * this holds whatever either of them made of it. An archive passes `trees` empty: what is
 * in it is not asked about file by file, so the folder's judgement does not cover it.
 */
export function assertSearchedJudged(
	judged: JudgedCall | undefined,
	roots: Iterable<string>,
	trees: readonly string[] = judged?.trees ?? [],
): void {
	if (!judged) return;
	for (const root of roots) {
		// An internal URL opens no path of its own.
		if (!path.isAbsolute(root)) continue;
		const keys = approvalCacheKeysForPath(root);
		if (!keys.every(key => judged.targets.has(key) || trees.some(tree => key.startsWith(tree)))) refuse();
	}
}

/** Right before a search looks into the folders of `roots`: each folder was judged with everything below it. */
export function assertTreesJudged(judged: JudgedCall | undefined, roots: Iterable<string>): void {
	if (!judged) return;
	for (const root of roots) {
		if (!path.isAbsolute(root)) continue;
		for (const key of approvalCacheKeysForPath(root)) {
			const covered = judged.trees.some(tree => (key + path.sep).startsWith(tree));
			if (!covered && fs.statSync(key, { throwIfNoEntry: false })?.isDirectory()) refuse();
		}
	}
}
