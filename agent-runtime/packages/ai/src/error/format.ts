import {
	type CapturedHttpErrorResponse,
	finalizeErrorMessage,
	type RawHttpRequestDump,
	rewriteClinePassError,
	rewriteCopilotError,
} from "../utils/http-inspector";
import { formatErrorMessageWithRetryAfter } from "../utils/retry-after";
import { isOpenCodeFreeTierGateMessage, LLAMA_CPP_TOOL_CALL_PARSE_PATTERN } from "./flags";

function rewriteOllamaToolCallJsonError(message: string): string {
	if (!LLAMA_CPP_TOOL_CALL_PARSE_PATTERN.test(message)) return message;
	return `Local Ollama model emitted malformed tool-call JSON and llama.cpp rejected it (HTTP 500). This is usually a deterministic model-output failure after context degradation, not a transient server outage; reload the model or reduce context, then retry.\n${message}`;
}

/** Matched on provider text (not provider id) so custom providers fronting Zen get it too. */
function rewriteOpenCodeFreeTierError(message: string): string {
	if (!isOpenCodeFreeTierGateMessage(message)) return message;
	return `OpenCode Console only serves its free models to the OpenCode app, so omp cannot use this one; your key still works for paid Console models. Pick another model with /model, or run this one in OpenCode.\n${message}`;
}

/** Inputs that steer {@link formatMessage}'s formatter selection. */
export interface FormatMessageOptions {
	rawRequestDump?: RawHttpRequestDump;
	capturedErrorResponse?: CapturedHttpErrorResponse;
	provider?: string;
}

/** Format a provider error into a user-facing message (raw dump when supplied, otherwise lightweight retry-after). */
export async function formatMessage(error: unknown, opts: FormatMessageOptions = {}): Promise<string> {
	let message = opts.rawRequestDump
		? await finalizeErrorMessage(error, opts.rawRequestDump, opts.capturedErrorResponse)
		: formatErrorMessageWithRetryAfter(error);
	if (opts.provider === "github-copilot") message = rewriteCopilotError(message, error, opts.provider);
	if (opts.provider === "cline-pass") message = rewriteClinePassError(message, opts.provider);
	if (opts.provider === "ollama") message = rewriteOllamaToolCallJsonError(message);
	return rewriteOpenCodeFreeTierError(message);
}
