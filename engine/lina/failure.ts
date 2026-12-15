import type { AssistantMessage } from "@lina-engine/ai";
import * as AIError from "@lina-engine/ai/error";

/** How a failed model request failed (lina#166). A part's move reads it (`parts.ts`), and its `usage` frame carries it. */
export type FailureKind =
	| "not_served"
	| "transient"
	| "limited"
	| "quota"
	| "sign_in"
	| "refusal"
	| "malformed"
	| "too_long"
	| "unknown";

export type Failed = Pick<
	AssistantMessage,
	"errorStatus" | "errorCode" | "errorId" | "errorMessage" | "stopDetails"
>;

/** The one kind of a failed request. A failure nothing here names is `unknown`, never a guess. */
export function failureKind(message: Failed, wait: number | undefined): FailureKind {
	const status = message.errorStatus,
		code = message.errorCode;
	const flagged = (flag: AIError.Flag) => AIError.is(message.errorId, flag);
	if (
		message.stopDetails?.type === "refusal" ||
		message.stopDetails?.type === "sensitive" ||
		flagged(AIError.Flag.ContentBlocked) ||
		flagged(AIError.Flag.AccountPolicy) ||
		code === "content_filter"
	)
		return "refusal";
	if (flagged(AIError.Flag.UsageLimit) || code === "account_limit") return "quota";
	if (flagged(AIError.Flag.AuthFailed) || code === "model_authentication" || status === 401 || status === 403)
		return "sign_in";
	if (status === 404 && code === "model_not_found") return "not_served";
	if (status === 429) return wait === undefined ? "limited" : "transient";
	const cut =
		status === undefined &&
		(flagged(AIError.Flag.Transient) || flagged(AIError.Flag.Timeout)) &&
		!flagged(AIError.Flag.Abort) &&
		!flagged(AIError.Flag.UserInterrupt) &&
		!flagged(AIError.Flag.SilentAbort);
	if ((status !== undefined && status >= 500 && status <= 599) || cut) return "transient";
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
