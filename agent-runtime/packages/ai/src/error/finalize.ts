import { isRecord } from "@lina-agent-runtime/utils";
import type { Api } from "../types";
import type { AbortSourceTracker } from "../utils/abort";
import {
	type CapturedHttpErrorResponse,
	type RawHttpRequestDump,
	stripRawHttpRequestDiagnostics,
} from "../utils/http-inspector";
import { stripRetryAfterHint } from "../utils/retry-after";
import { callerAbortReason } from "./abort";
import { addFlag, classify, classifyMessage, Flag, status } from "./flags";
import { formatMessage } from "./format";
import { isModelScopedLimit, isUsageLimitOutcome } from "./rate-limit";

/** Context a provider catch block hands to {@link finalize}. */
export interface FinalizeOptions {
	api?: Api;
	provider?: string;
	model?: string;
	signal?: AbortSignal;
	abortTracker?: AbortSourceTracker;
	rawRequestDump?: RawHttpRequestDump;
	capturedErrorResponse?: CapturedHttpErrorResponse;
}

/** Error bundle assigned onto an `AssistantMessage`. */
export interface FinalizeResult {
	id: number;
	status: number | undefined;
	stopReason: "aborted" | "error";
	message: string;
	modelScoped: boolean;
	/** Explicit `error.code` only (normalized provider code may also come from `error.type`). */
	code?: string;
	/** Relay-reported upstream answer (`error.gateway`). */
	gateway?: { status: number; code?: string };
}

function gatewayAnswer(error: unknown): FinalizeResult["gateway"] {
	const said = isRecord(error) ? error.gateway : undefined;
	if (!isRecord(said) || typeof said.status !== "number") return undefined;
	return { status: said.status, ...(typeof said.code === "string" && { code: said.code }) };
}

/** Build the classified error bundle for a provider catch block; formatter errors never throw past `stream.end()`. */
export async function finalize(error: unknown, opts: FinalizeOptions = {}): Promise<FinalizeResult> {
	const aborted = opts.abortTracker ? opts.abortTracker.wasCallerAbort() : opts.signal?.aborted === true;
	const errorStatus = status(error);
	const currentStatus = errorStatus ?? opts.capturedErrorResponse?.status;
	const body = opts.capturedErrorResponse?.bodyJson;
	const code = isRecord(body) && isRecord(body.error) ? body.error.code : undefined;
	const gateway = isRecord(body) ? gatewayAnswer(body.error) : undefined;

	let message: string;
	try {
		const localReason = opts.abortTracker?.getLocalAbortReason();
		const callerReason = opts.abortTracker
			? opts.abortTracker.getCallerAbortReason()
			: callerAbortReason(opts.signal);
		message = localReason?.message ?? callerReason ?? (await formatMessage(error, opts));
	} catch {
		message = error instanceof Error ? error.message : String(error);
	}
	const withoutDump = stripRawHttpRequestDiagnostics(message);
	const cause = stripRetryAfterHint(withoutDump);
	let blankUsageLimit = false;
	if (!cause.trim()) {
		// Blank 429/402 without a retry hint is a usage limit on status alone; keep hint/dump suffixes intact.
		blankUsageLimit = cause === withoutDump && isUsageLimitOutcome(currentStatus, cause);
		message = `${describeBlankError(error, opts.provider, currentStatus, blankUsageLimit)}${message.slice(cause.length)}`;
	}

	// Place captured status at the cause-chain root so terminal 4xx policy governs nested diagnostics.
	const classificationError =
		errorStatus === undefined && currentStatus !== undefined ? { status: currentStatus, cause: error } : error;

	const id = classifyMessage({
		api: opts.api,
		provider: opts.provider,
		model: opts.model,
		errorId: classify(classificationError, opts.api),
		errorMessage: message,
		errorStatus: currentStatus,
	});

	return {
		id: blankUsageLimit ? addFlag(id, Flag.UsageLimit) : id,
		status: currentStatus,
		stopReason: aborted ? "aborted" : "error",
		message,
		modelScoped: isModelScopedLimit(error),
		...(typeof code === "string" && { code }),
		...(gateway && { gateway }),
	};
}

function describeBlankError(
	error: unknown,
	provider: string | undefined,
	httpStatus: number | undefined,
	usageLimit: boolean,
): string {
	const prefix = `${provider ?? "Provider"} request failed:`;
	// Keep blank usage-limit text opaque for downstream text-based usage/billing checks.
	if (usageLimit) return `${prefix} HTTP ${httpStatus} (no body)`;
	const details: string[] = [];
	if (httpStatus !== undefined) details.push(`HTTP ${httpStatus}`);
	if (typeof error === "object" && error !== null && "code" in error && typeof error.code === "string" && error.code) {
		details.push(error.code);
	}
	const cause = error instanceof Error && error.cause instanceof Error ? error.cause.message.trim() : "";
	if (cause) details.push(cause);
	if (details.length === 0) {
		details.push(error instanceof Error ? `${error.name} without a message` : `${String(error)} thrown`);
	}
	return `${prefix} ${details.join(", ")}`;
}
