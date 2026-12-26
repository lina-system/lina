import { isRecord } from "../utils";

/** Otari credential persisted by `/login otari`: a workspace key plus the API root it authenticates against. */
export interface OtariCredential {
	token: string;
	baseUrl?: string;
}

/** Parses a structured login credential or a plain key; null when empty or malformed. */
export function parseOtariCredential(value: string): OtariCredential | null {
	const trimmed = value.trim();
	if (!trimmed) return null;
	if (!trimmed.startsWith("{")) return { token: trimmed };
	try {
		const parsed: unknown = JSON.parse(trimmed);
		if (!isRecord(parsed) || typeof parsed.token !== "string" || !parsed.token.trim()) return null;
		if (parsed.baseUrl !== undefined && typeof parsed.baseUrl !== "string") return null;
		const credential: OtariCredential = { token: parsed.token.trim() };
		const baseUrl = parsed.baseUrl?.trim().replace(/\/+$/, "");
		if (baseUrl) credential.baseUrl = baseUrl;
		return credential;
	} catch {
		return null;
	}
}
