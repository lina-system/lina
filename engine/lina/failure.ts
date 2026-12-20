import type { AssistantMessage } from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";

/** How a failed model request failed (lina#166). A part's move reads it (`parts.ts`), and its `usage` frame carries it. */
export type FailureKind =
	| "not_served"
	| "transient"
	| "quota"
	| "sign_in"
	| "refusal"
	| "malformed"
	| "too_long"
	| "unknown";

export type Failed = Partial<
	Pick<
		AssistantMessage,
		"errorStatus" | "errorCode" | "errorId" | "errorMessage" | "stopDetails" | "gatewayStatus" | "gatewayCode"
	>
>;

/** The one kind of a failed request, by the answer the engine received. A failure nothing here names is `unknown`, never a guess. */
export function failureKind(message: Failed, wait: number | undefined): FailureKind {
	const status = message.errorStatus,
		code = message.errorCode;
	const flagged = (flag: AIError.Flag) => AIError.is(message.errorId, flag);
	if (flagged(AIError.Flag.UsageLimit) || code === "account_limit") return "quota";
	if (flagged(AIError.Flag.AuthFailed) || code === "model_authentication") return "sign_in";
	if (status === 404 && code === "model_not_found") return "not_served";
	if (status === 429) return wait === undefined ? "unknown" : "transient";
	const cut =
		status === undefined &&
		(flagged(AIError.Flag.Transient) || flagged(AIError.Flag.Timeout)) &&
		!flagged(AIError.Flag.Abort) &&
		!flagged(AIError.Flag.UserInterrupt) &&
		!flagged(AIError.Flag.SilentAbort);
	if ((status !== undefined && status >= 500 && status <= 599) || cut) return "transient";
	if (
		message.stopDetails?.type === "refusal" ||
		message.stopDetails?.type === "sensitive" ||
		flagged(AIError.Flag.ContentBlocked) ||
		flagged(AIError.Flag.AccountPolicy) ||
		code === "content_filter"
	)
		return "refusal";
	if (status === 401 || status === 403) return "sign_in";
	if (flagged(AIError.Flag.ContextOverflow) || status === 413) return "too_long";
	if (
		status === 400 ||
		status === 422 ||
		flagged(AIError.Flag.Grammar) ||
		flagged(AIError.Flag.PayloadRejected)
	)
		return "malformed";
	return "unknown";
}

/**
 * The kind a request's record keeps: by the gateway's own answer when the core's relay passed it on, since the relay
 * answers `502` for most of them. What a part does next reads {@link failureKind}, but for a model not served
 * (`parts.ts`).
 */
export function recordedKind(message: Failed, wait: number | undefined): FailureKind {
	if (message.gatewayStatus === undefined) return failureKind(message, wait);
	const errorCode = message.gatewayCode ?? message.errorCode;
	return failureKind({ ...message, errorStatus: message.gatewayStatus, errorCode }, wait);
}
