/**
 * xAI access-token JWT payload decoder retained for `providers/xai-base-url.ts`.
 * OAuth discovery, login, and billing flows were removed (#98).
 */
import { isRecord } from "@lina-agent-runtime/utils";

/** Decode an xAI access-token JWT payload without verifying its signature. */
export function parseXAIAccessTokenPayload(jwt: string): Record<string, unknown> | null {
	try {
		if (typeof jwt !== "string" || !jwt.includes(".")) return null;
		const parts = jwt.split(".");
		if (parts.length < 2) return null;
		const payloadPart = parts[1];
		if (!payloadPart) return null;
		const decoded = Buffer.from(payloadPart, "base64url").toString("utf8");
		const payload = JSON.parse(decoded) as unknown;
		return isRecord(payload) ? payload : null;
	} catch {
		return null;
	}
}
