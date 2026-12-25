import type { ReaderFeed } from "@lina-agent-runtime/natives";

/** The text a read held of each file or page. A symbol key, so no session line and no model request carries it. */
export const kReadOriginals = Symbol("read.originals");

/** Why a web read gave no page. */
export type ReadFailureCode =
	| "timeout"
	| "rate_limited"
	| "refused"
	| "blocked"
	| "not_found"
	| "server_error"
	| "http_error"
	| "unreadable_feed"
	| "unreadable_document"
	| "needs_javascript"
	| "private_address"
	| "unreachable";

export interface ReadFailure {
	code: ReadFailureCode;
	/** The HTTP status; absent when no response came. */
	status?: number;
	/** The wait the response asked for, in whole seconds. */
	retryAfterS?: number;
}

export interface ReadOriginal {
	kind: "file" | "web_page";
	/** The absolute path or the address. */
	source: string;
	text: string;
	/** Where the page was after redirects. */
	finalUrl?: string;
	feed?: ReaderFeed;
	/** Set when the address gave no page; `text` is empty then, but for the source of a challenge page read raw. */
	failure?: ReadFailure;
	/** `text` is the source as served, read with `:raw`, and not what the page or feed says. */
	raw?: boolean;
	/** `text` is only what the page shows before its scripts run, or its summary for link previews. */
	needsJavascript?: boolean;
	/** The address answered with an image or another file that has no text to keep; `text` is empty then. */
	noText?: boolean;
}

export interface WithReadOriginals {
	[kReadOriginals]?: ReadOriginal[];
}
