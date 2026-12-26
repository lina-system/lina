/** Which AWS credential-resolution path failed. */
export type AwsCredentialsErrorKind =
	| "resolution"
	| "sso-token-missing"
	| "sso-token-expired"
	| "sso-role"
	| "credential-process"
	| "web-identity"
	| "container"
	| "profile"
	| "assume-role";

/** A failure resolving AWS credentials for the Bedrock provider. */
export class AwsCredentialsError extends Error {
	readonly kind: AwsCredentialsErrorKind;

	constructor(message: string, kind: AwsCredentialsErrorKind, options?: { cause?: unknown }) {
		super(message, options?.cause === undefined ? undefined : { cause: options.cause });
		this.name = "AwsCredentialsError";
		this.kind = kind;
	}
}

/** Why an AWS event-stream frame was rejected (`malformed` wire bytes or `truncated` EOF). */
export type EventStreamFrameErrorKind = "malformed" | "truncated";

/** A malformed or truncated AWS event-stream frame. */
export class EventStreamFrameError extends Error {
	readonly kind: EventStreamFrameErrorKind;

	constructor(detail: string, kind: EventStreamFrameErrorKind = "malformed") {
		super(`eventstream: ${detail}`);
		this.name = "EventStreamFrameError";
		this.kind = kind;
	}
}
