/**
 * Request-time base URL redirect for Xiaomi Token Plan (`tp-`/`ttp-`) keys.
 * Login flows were removed (LINA has no provider sign-in, #98).
 */
import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { isXiaomiTokenPlanKey } from "@lina-agent-runtime/catalog/wire/xiaomi-token-plan";

const PROVIDER_ID = "xiaomi";

/**
 * Bundled and cached generic Xiaomi rows pin the standard host, which rejects
 * Token Plan keys. Redirect only that standard host (or a missing URL); keep
 * deliberate custom/regional endpoints and ordinary keys unchanged.
 */
export function resolveXiaomiRequestBaseUrl(
	model: { provider?: string; baseUrl?: string },
	apiKey: string | undefined,
): string | undefined {
	const provider = model.provider ?? "";
	const region = /^xiaomi-token-plan-(sgp|ams|cn)$/.exec(provider)?.[1];
	if (provider !== PROVIDER_ID && region === undefined) return model.baseUrl;
	if (apiKey === undefined || !isXiaomiTokenPlanKey(apiKey)) return model.baseUrl;
	if (model.baseUrl !== undefined) {
		let hostname: string;
		try {
			hostname = new URL(model.baseUrl).hostname;
		} catch {
			return model.baseUrl;
		}
		if (hostname !== "api.xiaomimimo.com") return model.baseUrl;
	}
	const login = authPolicyFor(`xiaomi-token-plan-${region ?? "sgp"}`)?.login;
	if (login?.kind !== "api-key" || login.validate?.kind !== "chat-completions") return model.baseUrl;
	return login.validate.baseUrl;
}
