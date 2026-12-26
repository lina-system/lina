import { extractHttpStatusFromError } from "@lina-agent-runtime/utils";
import { ProviderHttpError } from "./classes";
import {
	classify,
	Flag,
	is,
	isAccountPolicyError,
	isClinePassSurfaceGateMessage,
	isClientAccessDisabledMessage,
	isOAuthExpiry,
	isOpenCodeFreeTierGateMessage,
	isUsageLimit,
	status,
} from "./flags";
import { OAuthError } from "./oauth";
import { isConcurrencyCapExclusion, isUsageLimitOutcome } from "./rate-limit";

const REVOKED_OAUTH_BEARER_PATTERN = /\bOAuth token has been revoked\b/i;
const INVALIDATED_OAUTH_TOKEN_PATTERN = /\binvalidated oauth token\b/i;
const ANTHROPIC_OAUTH_ORG_DENIAL_PATTERN =
	/\boauth_not_allowed_for_organization\b|\bOAuth authentication is currently not allowed for this organization\b/i;

function errorText(error: unknown): string | undefined {
	return error instanceof Error ? error.message : typeof error === "string" ? error : undefined;
}

/** Whether an OAuth refresh failure permanently invalidates the credential; provider verdict on cause chain wins. */
export function isDefinitiveOAuthFailure(error: unknown): boolean {
	const verdict = oauthGrantVerdict(error);
	if (verdict !== undefined) return verdict;
	if (is(classify(error), Flag.OAuthExpiry)) return true;
	return isOAuthExpiry(error instanceof Error ? error.message : String(error));
}

function oauthGrantVerdict(error: unknown, depth = 0): boolean | undefined {
	if (depth > 6 || !(error instanceof Error)) return undefined;
	if (error instanceof OAuthError && error.definitive !== undefined) return error.definitive;
	return oauthGrantVerdict(error.cause, depth + 1);
}

function upstreamFailure(error: unknown): { status: number | undefined; message: string | undefined } {
	let httpStatus = extractHttpStatusFromError(error);
	let message = errorText(error);
	if (typeof error === "object" && error !== null) {
		if (httpStatus === undefined && "errorStatus" in error && typeof error.errorStatus === "number") {
			httpStatus = error.errorStatus;
		}
		if (message === undefined && "errorMessage" in error && typeof error.errorMessage === "string") {
			message = error.errorMessage;
		}
	}
	return { status: httpStatus ?? (message ? extractHttpStatusFromError({ message }) : undefined), message };
}

/** Anthropic 403 revoked bearer: unlike other 403s the login may be intact, so refresh like a 401. */
export function isRevokedOAuthBearerError(error: unknown): boolean {
	const { status, message } = upstreamFailure(error);
	return status === 403 && message !== undefined && REVOKED_OAUTH_BEARER_PATTERN.test(message);
}

/** Whether an upstream response explicitly says the supplied OAuth bearer was invalidated. */
export function isInvalidatedOAuthTokenError(error: unknown): boolean {
	if (typeof error === "object" && error !== null && "errorMessage" in error) {
		const errorMessage =
			"errorClassificationMessage" in error ? error.errorClassificationMessage : error.errorMessage;
		if (typeof errorMessage === "string" && INVALIDATED_OAUTH_TOKEN_PATTERN.test(errorMessage)) return true;
	}
	const message = errorText(error);
	return message !== undefined && INVALIDATED_OAUTH_TOKEN_PATTERN.test(message);
}

/** Whether Anthropic explicitly refused OAuth for the account's organization, not just this request. */
export function isAnthropicOAuthOrganizationDenial(provider: string, error: unknown): boolean {
	if (provider !== "anthropic") return false;
	const rawStatus = typeof error === "string" ? /^\s*(\d{3})\b/.exec(error)?.[1] : undefined;
	const responseStatus = status(error) ?? (rawStatus === undefined ? undefined : Number(rawStatus));
	if (responseStatus !== undefined && responseStatus !== 403) return false;
	if (error instanceof ProviderHttpError && error.code === "oauth_not_allowed_for_organization") return true;
	return ANTHROPIC_OAUTH_ORG_DENIAL_PATTERN.test(errorText(error) ?? "");
}

/** Whether an upstream failure should retry through the credential resolver (transient 429s stay in backoff). */
export function isAuthRetryableError(error: unknown): boolean {
	if (error instanceof OAuthError && error.kind === "token-refresh") return true;
	const { status, message } = upstreamFailure(error);
	// Client-wide or per-model surface gates fail identically on every sibling credential.
	if (isClientAccessDisabledMessage(message)) return false;
	if (isUsageLimit(error) || isAccountPolicyError(error) || isInvalidatedOAuthTokenError(error)) return true;
	if (
		isConcurrencyCapExclusion(status, message) ||
		isClinePassSurfaceGateMessage(message) ||
		isOpenCodeFreeTierGateMessage(message)
	) {
		return false;
	}
	if (status === 401 || status === 403) return true;
	return isUsageLimitOutcome(status, message);
}
