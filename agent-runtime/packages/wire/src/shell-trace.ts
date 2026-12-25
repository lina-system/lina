/**
 * `ShellTrace`: the live model of one embedded-shell run, produced by lina-agent-runtime-shell's
 * `RunTrace` (`crates/shell/src/bash/trace.rs`), polled over napi, carried in
 * the bash tool's `details.trace`, and forwarded verbatim to Tern as the `shell`
 * node's props. Every offset is a BYTE offset; UIs convert bytes to characters
 * when the script is not ASCII. Fields at their default are omitted.
 */

/**
 * Bytes a run produced (expansions, assignments, eval bodies, diagnostics):
 * a string when they are UTF-8, else the raw byte values. Nothing is replaced,
 * so values and byte offsets stay exactly what the engine recorded.
 */
export type ShellTraceBytes = string | number[];

/** NodeKind of the engine's AST, snake_case. `assign` and `word` are not statements. */
export type ShellTraceNodeKind =
	| "and_or"
	| "pipeline"
	| "simple"
	| "brace"
	| "subshell"
	| "if"
	| "while"
	| "until"
	| "for"
	| "arith_for"
	| "select"
	| "case"
	| "arith"
	| "cond"
	| "func_def"
	| "coproc"
	| "assign"
	| "word";

/** How the engine resolved a simple command's name. */
export type ShellTraceResolved =
	| "function"
	| "intrinsic"
	| "tool"
	| "native"
	| "device"
	| "self_shell"
	| "external"
	| "not_found"
	| "none";

/** Derived at snapshot time (contract §3); always present. */
export type ShellTraceState = "pending" | "running" | "ok" | "fail" | "skipped";

export interface ShellTraceRedir {
	fd: number;
	op: string;
	target: ShellTraceBytes;
}

export interface ShellTraceDiag {
	code: string;
	message: ShellTraceBytes;
}

/** One AST node of a unit; the unit's `nodes` index is the AstNodeId. */
export interface ShellTraceNode {
	k: ShellTraceNodeKind;
	/** Byte span relative to the unit source. */
	lo: number;
	hi: number;
	/** Parent node id; absent for the root. */
	p?: number;
	state: ShellTraceState;
	/** CmdStart count. */
	runs?: number;
	/** CmdStart − CmdEnd. */
	live?: number;
	/** Status of the last CmdEnd. */
	st?: number;
	/** CmdEnds with a non-zero status. */
	fails?: number;
	/** Sum of `dur_ns` over the ended runs. */
	ns?: number;
	/** `t_ns` of the last CmdStart, relative to RunStart. */
	at?: number;
	/** Last CmdExpanded argv (each arg ≤ 256 bytes, ≤ 64 args). */
	argv?: ShellTraceBytes[];
	/** The full argv length when `argv` was cut. */
	argc?: number;
	/** Last CmdExpanded assigns. */
	env?: [ShellTraceBytes, ShellTraceBytes][];
	res?: ShellTraceResolved;
	redirs?: ShellTraceRedir[];
	/** Pipestatus of the last CmdEnd. */
	pipe?: number[];
	/** Last IterStart n. */
	iter?: number;
	/** LoopEnd iterations. */
	iters?: number;
	/** Last Branch decision. */
	taken?: boolean;
	/** A Background event named this node. */
	bg?: boolean;
	/** Last Spawn pid. */
	pid?: number;
	/** Actual last command completion timestamp and trace revision. */
	end_ns?: number;
	end_seq?: number;
}

/** One compiled unit (a top-level command, or an eval/function body). */
export interface ShellTraceUnit {
	/** Byte offset of the unit inside `script`; absent when the unit is not part of the script. */
	at?: number;
	/** 1-based script line. */
	line: number;
	/** Exact UTF-8 source byte length, including heredocs; absent in older traces. */
	bytes?: number;
	/** The unit's source; present only for unlocated units (an eval or function body). */
	source?: ShellTraceBytes;
	/** Opaque canonical native syntax archive. Only lina-agent-runtime-shell may interpret it. */
	syntax?: unknown;
	/** Compiler-known wrapper bytes removed from this unit's displayed source. */
	projection?: number;
	/** Script a callout (`timeout`, `git`, `xargs`, …) ran for its operands, or a script file run in place of the program a command named (`ENOEXEC`); its calling command stands for it. */
	callout?: boolean;
	/** Command (unit index, node id) that ran this unit's script when the script is not literal in it: `eval "$x"`, `.`, a nested shell's file. */
	runner?: { unit: number; node: number };
	nodes: ShellTraceNode[];
}

/** Exact output/execution identity; repeated visits to one node have distinct seq values. */
export interface ShellTraceCommandTag {
	/** Actual engine field: descendant vprocs without a root run queue use 0.
	 * Do not reject those tags; capture generation and explicit fork events
	 * establish run ownership, while vpid/seq distinguish the producer. */
	run: number;
	vpid: number;
	seq: number;
}

/** Proven byte fragment of a decoded scalar spanning different producers.
 * The containing Output has no single primary producer; these at-most-four
 * bytes retain the exact contributing executions without guessing ownership. */
export interface ShellTraceOutputContributor {
	t_ns: number;
	bytes: number[];
	command?: ShellTraceCommandTag;
	vpid?: number;
	u?: number;
	n?: number;
}

/** Bounded replay journal entry. Missing u/n explicitly means unknown attribution. */
export interface ShellTraceHistoryEvent {
	/** Trace revision, including coalesced output growth. */
	seq: number;
	/** Measured monotonic engine/host nanoseconds since RunStart, like node.at. */
	t_ns: number;
	/** Original engine event sequence; absent for Output callbacks. */
	event_seq?: number;
	/** Zero-based actual minimizer segment submission; lifecycle entries remain real engine events. */
	segment?: number;
	/** The last real root RunEnd finalized the entire logical segmented call. */
	logicalEnd?: boolean;
	/** Actual host outcome after output/close draining, without replacing engine status. */
	logicalStatus?: number;
	/** Actual emitting vproc, present on semantic entries even without a command tag. */
	vpid?: number;
	kind:
		| "CmdStart"
		| "CmdExpanded"
		| "CmdEnd"
		| "Pipeline"
		| "Branch"
		| "IterStart"
		| "LoopEnd"
		| "Background"
		| "FuncEnter"
		| "FuncExit"
		| "Assign"
		| "RunStart"
		| "RunEnd"
		| "Output"
		| "Diag"
		| "Exit"
		| "ErrExit"
		| "Spawn";
	u?: number;
	n?: number;
	command?: ShellTraceCommandTag;
	status?: number;
	dur_ns?: number;
	pipestatus?: number[];
	argv?: ShellTraceBytes[];
	assigns?: [ShellTraceBytes, ShellTraceBytes][];
	resolved?: ShellTraceResolved;
	redirs?: ShellTraceRedir[];
	name?: ShellTraceBytes;
	value?: ShellTraceBytes;
	full_len?: number;
	scope?: string;
	iteration?: number;
	iterations?: number;
	taken?: boolean;
	construct?: string;
	/** `Output` text is always a string (undecodable bytes arrive as U+FFFD); `Diag` text is run bytes. */
	text?: ShellTraceBytes;
	contributors?: ShellTraceOutputContributor[];
	/** Final visible capture descriptor; merged stderr uses stdout's descriptor. */
	fd?: number;
	pid?: number;
}

export interface ShellTrace {
	v: 1;
	/** Semantic/output revision, including assignments/coalesced bytes; monotonic poll key. */
	seq: number;
	/** Root RunEnd status; absent while running. */
	status?: number;
	/** Actual root vproc, even if history trimming removed its RunStart. */
	rootVpid?: number;
	/** Run clock (ns since RunStart) at the last folded event. */
	t_ns: number;
	/** The command text given at construction. */
	script: string;
	/** Compiled units, in announce order. Scripts read at runtime (`.`, `eval`, a nested
	 * shell's file) are kept for their first 1,024 syntax nodes and 64 KiB of source; every
	 * later such unit, and every function defined in one, shares one unit without source,
	 * syntax or nodes, whose events are not journaled. */
	units: ShellTraceUnit[];
	/** Newest ≤20,000 semantic/output records, ≤2 MiB visible output and ≤8 MiB retained payload.
	 * Adjacent output from the same execution may coalesce; its seq changes
	 * when text grows. Consumers must replace the full journal on revision. */
	history?: ShellTraceHistoryEvent[];
	/** True when any replay record or output byte was evicted. */
	historyTruncated?: boolean;
	/** The last ≤ 8 diagnostics. */
	diags?: ShellTraceDiag[];
}

type Guard<T> = (value: unknown) => value is T;

const NODE_KINDS = new Set<string>([
	"and_or",
	"pipeline",
	"simple",
	"brace",
	"subshell",
	"if",
	"while",
	"until",
	"for",
	"arith_for",
	"select",
	"case",
	"arith",
	"cond",
	"func_def",
	"coproc",
	"assign",
	"word",
]);
const RESOLVED_KINDS = new Set<string>([
	"function",
	"intrinsic",
	"tool",
	"native",
	"device",
	"self_shell",
	"external",
	"not_found",
	"none",
]);
const TRACE_STATES = new Set<string>(["pending", "running", "ok", "fail", "skipped"]);
const HISTORY_KINDS = new Set<string>([
	"CmdStart",
	"CmdExpanded",
	"CmdEnd",
	"Pipeline",
	"Branch",
	"IterStart",
	"LoopEnd",
	"Background",
	"FuncEnter",
	"FuncExit",
	"Assign",
	"RunStart",
	"RunEnd",
	"Output",
	"Diag",
	"Exit",
	"ErrExit",
	"Spawn",
]);

const NODE_NUM_KEYS = ["p", "runs", "live", "st", "fails", "ns", "at", "argc", "iter", "iters", "pid"];
const HISTORY_NUM_KEYS = [
	"event_seq",
	"segment",
	"logicalStatus",
	"vpid",
	"u",
	"n",
	"status",
	"dur_ns",
	"full_len",
	"iteration",
	"iterations",
	"fd",
	"pid",
];

const record: Guard<Record<string, unknown>> = (v): v is Record<string, unknown> =>
	typeof v === "object" && v !== null && !Array.isArray(v);
const finite: Guard<number> = (v): v is number => typeof v === "number" && Number.isFinite(v);
const str: Guard<string> = (v): v is string => typeof v === "string";
const bool: Guard<boolean> = (v): v is boolean => typeof v === "boolean";
const arrOf =
	<T>(check: (item: unknown) => boolean): Guard<T[]> =>
	(v): v is T[] =>
		Array.isArray(v) && v.every(check);
const oneOf =
	(set: ReadonlySet<string>) =>
	(v: unknown): boolean =>
		typeof v === "string" && set.has(v);
const opt = (obj: Record<string, unknown>, key: string, check: (item: unknown) => boolean): boolean =>
	obj[key] === undefined || check(obj[key]);
const optAll = (obj: Record<string, unknown>, keys: readonly string[], check: (item: unknown) => boolean): boolean =>
	keys.every(key => opt(obj, key, check));

const byteValues = arrOf<number>(b => finite(b) && Number.isInteger(b) && b >= 0 && b <= 255);
const bytes: Guard<ShellTraceBytes> = (v): v is ShellTraceBytes => str(v) || byteValues(v);
const byteList = arrOf<ShellTraceBytes>(bytes);
const numbers = arrOf<number>(finite);
const bytePairs = arrOf<[ShellTraceBytes, ShellTraceBytes]>(
	item => Array.isArray(item) && item.length === 2 && bytes(item[0]) && bytes(item[1]),
);
const resolved = oneOf(RESOLVED_KINDS);
const redirection = (v: unknown): boolean => record(v) && finite(v.fd) && str(v.op) && bytes(v.target);
const redirections = arrOf<ShellTraceRedir>(redirection);
const commandTag = (v: unknown): boolean => record(v) && finite(v.run) && finite(v.vpid) && finite(v.seq);
const diag = (v: unknown): boolean => record(v) && str(v.code) && bytes(v.message);
const outputContributor = (v: unknown): boolean =>
	record(v) &&
	finite(v.t_ns) &&
	byteValues(v.bytes) &&
	optAll(v, ["u", "n", "vpid"], finite) &&
	opt(v, "command", commandTag);

function traceNode(v: unknown): boolean {
	return (
		record(v) &&
		finite(v.lo) &&
		finite(v.hi) &&
		oneOf(NODE_KINDS)(v.k) &&
		oneOf(TRACE_STATES)(v.state) &&
		optAll(v, NODE_NUM_KEYS, finite) &&
		opt(v, "argv", byteList) &&
		opt(v, "env", bytePairs) &&
		opt(v, "res", resolved) &&
		opt(v, "redirs", redirections) &&
		opt(v, "pipe", numbers) &&
		optAll(v, ["taken", "bg"], bool)
	);
}

function traceUnit(v: unknown): boolean {
	return (
		record(v) &&
		finite(v.line) &&
		optAll(v, ["at", "bytes"], finite) &&
		opt(v, "source", bytes) &&
		opt(v, "callout", bool) &&
		arrOf<ShellTraceNode>(traceNode)(v.nodes)
	);
}

function historyEntry(v: unknown): boolean {
	return (
		record(v) &&
		finite(v.seq) &&
		finite(v.t_ns) &&
		oneOf(HISTORY_KINDS)(v.kind) &&
		optAll(v, HISTORY_NUM_KEYS, finite) &&
		optAll(v, ["name", "value", "text"], bytes) &&
		optAll(v, ["scope", "construct"], str) &&
		opt(v, "argv", byteList) &&
		opt(v, "assigns", bytePairs) &&
		opt(v, "redirs", redirections) &&
		opt(v, "resolved", resolved) &&
		opt(v, "pipestatus", numbers) &&
		optAll(v, ["taken", "logicalEnd"], bool) &&
		opt(v, "command", commandTag) &&
		opt(v, "contributors", arrOf(outputContributor)) &&
		(v.kind !== "Output" || (str(v.text) && finite(v.fd))) &&
		(v.kind !== "Assign" || (bytes(v.name) && bytes(v.value) && finite(v.full_len) && str(v.scope)))
	);
}

/** Validate an untrusted persisted/native trace, including nested nodes and replay entries.
 * Callers should memoize by input reference; validating a journal is linear in its retained size.
 * This guard never caches mutable input objects as trusted. */
export function isShellTrace(value: unknown): value is ShellTrace {
	return (
		record(value) &&
		value.v === 1 &&
		finite(value.seq) &&
		finite(value.t_ns) &&
		str(value.script) &&
		optAll(value, ["status", "rootVpid"], finite) &&
		arrOf<ShellTraceUnit>(traceUnit)(value.units) &&
		opt(value, "diags", arrOf(diag)) &&
		opt(value, "history", arrOf(historyEntry)) &&
		opt(value, "historyTruncated", bool)
	);
}
