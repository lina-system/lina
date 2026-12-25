/** Semantic colour of a node's chrome. */
export type TspTone = "neutral" | "accent" | "info" | "success" | "warning" | "error" | "pending" | "muted" | "user";

/** Per-span visual effect, clocked by the terminal. */
export type TspEffect = "shimmer" | "pulse" | "none";

export type TspTrayStatus = "failed" | "queued" | "running" | "done" | "stopped";

/** A node tree carried inside a prop (such as a hovercard), without wire ids. */
export interface TspPropNode {
	readonly k: string;
	readonly p?: Readonly<Record<string, unknown>>;
	readonly c?: readonly TspPropNode[];
	readonly key?: string;
}

/** One styled run of text. */
export interface TspSpan {
	t: string;
	from?: number;
	to?: number;
	s?: string;
	fg?: string;
	fx?: TspEffect;
	href?: string;
	status?: TspTrayStatus;
	hovercard?: TspPropNode;
}

/** Text given either as one plain string or as styled spans. */
export type TspText = string | readonly TspSpan[];
