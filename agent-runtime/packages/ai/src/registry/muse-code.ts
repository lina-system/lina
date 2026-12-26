import * as AIError from "../error";
import type { ProviderTransport } from "./build";

function parseMuseCodeCredential(value: string): { oauthAccessToken: string; apiKey: string } {
	let payload: unknown;
	try {
		payload = JSON.parse(value);
	} catch (cause) {
		throw new AIError.ConfigurationError("Muse Code credential is invalid; sign in again", { cause });
	}
	if (
		typeof payload !== "object" ||
		payload === null ||
		typeof (payload as Record<string, unknown>).oauthAccessToken !== "string" ||
		typeof (payload as Record<string, unknown>).apiKey !== "string"
	) {
		throw new AIError.ConfigurationError("Muse Code credential is invalid; sign in again");
	}
	const { oauthAccessToken, apiKey } = payload as { oauthAccessToken: string; apiKey: string };
	if (!oauthAccessToken.trim() || !apiKey.trim()) {
		throw new AIError.ConfigurationError("Muse Code credential is invalid; sign in again");
	}
	return { oauthAccessToken, apiKey };
}

/** Muse stores both the Meta account token and its subscription-minted Model API key in one OAuth bearer. */
export const museCodeTransport: ProviderTransport = {
	prepareRequest: (model, options) => {
		if (!options.apiKey) return { model, options };
		const { apiKey } = parseMuseCodeCredential(options.apiKey);
		return {
			model,
			options: {
				...options,
				apiKey,
				headers: { "x-api-version": "1.0.0", ...options.headers },
			},
		};
	},
	prepareModelDiscovery: config => {
		if (!config.apiKey) return { ...config, authenticated: false };
		const { apiKey } = parseMuseCodeCredential(config.apiKey);
		return { ...config, apiKey, authenticated: true };
	},
};
