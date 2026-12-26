/**
 * Minimal JWT expiry helpers retained for `registry/oauth/index.ts`.
 * Declarative login/token-exchange engines were removed (#98).
 */
export const NEVER_EXPIRES = 8.64e15;

/** Decodes a JWT payload without verification; `null` for malformed tokens. */
export function decodeJwtPayload(token: string): Record<string, unknown> | null {
	const parts = token.split(".");
	if (parts.length !== 3 || !parts[1]) return null;
	try {
		const decoded = JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8")) as unknown;
		return decoded !== null && typeof decoded === "object" ? (decoded as Record<string, unknown>) : null;
	} catch {
		return null;
	}
}

/** Epoch ms of a JWT `exp` claim minus `skewMs`, or undefined when absent. */
export function jwtExpiryMs(token: string, skewMs: number): number | undefined {
	const exp = decodeJwtPayload(token)?.exp;
	return typeof exp === "number" && Number.isFinite(exp) ? exp * 1000 - skewMs : undefined;
}
