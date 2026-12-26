import { attach, create, Flag } from "./flags";

/** A request cancelled by the caller's `AbortSignal` or a provider-local watchdog; carries {@link Flag.Abort}. */
export class AbortError extends Error {
	constructor(message = "Request was aborted", options?: { cause?: unknown }) {
		super(message, options?.cause === undefined ? undefined : { cause: options.cause });
		this.name = "AbortError";
		attach(this, create(Flag.Abort));
	}
}

/** Caller's explicit `abort(reason)` text (string or non-`AbortError` `Error`), or `undefined` for a bare `abort()`. */
export function callerAbortReason(signal: AbortSignal | undefined): string | undefined {
	const reason = signal?.reason;
	if (typeof reason === "string" && reason.trim().length > 0) return reason;
	if (reason instanceof Error && reason.name !== "AbortError" && reason.message.trim().length > 0)
		return reason.message;
	return undefined;
}
