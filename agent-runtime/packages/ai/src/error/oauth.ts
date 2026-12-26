import { attach, create, Flag } from "./flags";

/** Stage of an OAuth / device-code login flow that failed. */
export type OAuthErrorKind =
	| "http"
	| "validation"
	| "token-exchange"
	| "token-refresh"
	| "polling"
	| "timeout"
	| "device-auth"
	| "configuration"
	| "entitlement"
	| "discovery";

export interface OAuthErrorOptions {
	kind?: OAuthErrorKind;
	provider?: string;
	status?: number;
	cause?: unknown;
	/** RFC 6749 §5.2 `error` code the token endpoint refused with. */
	code?: string;
	/** Provider verdict on the persisted grant; overrides message heuristics in `isDefinitiveOAuthFailure`. */
	definitive?: boolean;
}

/** OAuth / device-code failure; `timeout`/`polling` are transient, `definitive` adds {@link Flag.OAuthExpiry}. */
export class OAuthError extends Error {
	readonly kind: OAuthErrorKind;
	readonly provider: string | undefined;
	readonly status: number | undefined;
	readonly code: string | undefined;
	readonly definitive: boolean | undefined;

	constructor(message: string, options: OAuthErrorOptions = {}) {
		super(message, options.cause === undefined ? undefined : { cause: options.cause });
		this.name = "OAuthError";
		this.kind = options.kind ?? "http";
		this.provider = options.provider;
		this.status = options.status;
		this.code = options.code;
		this.definitive = options.definitive;
		attach(
			this,
			options.definitive
				? create(Flag.AuthFailed, Flag.OAuthExpiry)
				: this.kind === "timeout" || this.kind === "polling"
					? create(Flag.Transient)
					: create(Flag.AuthFailed),
		);
	}
}
