/**
 * Typed accessors over the compiled auth stratum (`rules/auth/*.kdl`): per
 * provider display metadata, env-var fallbacks and the declarative login /
 * refresh flow that `@lina-agent-runtime/ai`'s registry engines interpret.
 */
import rules from "./rules.json";
import type { CompiledAuthProvider } from "./types";
import { UNREGISTERED_PROVIDERS } from "./unregistered-providers";

interface AuthIndex {
	providers: readonly CompiledAuthProvider[];
	byId: Record<string, CompiledAuthProvider>;
	/** Instants at which a scheduled `disabled … from=` takes effect, ascending. */
	scheduledDisables: readonly number[];
}

let authIndex: AuthIndex | undefined;

function ensureAuth(): AuthIndex {
	if (authIndex !== undefined) return authIndex;
	const providers = (rules.auth.providers as readonly CompiledAuthProvider[]).filter(
		p => !UNREGISTERED_PROVIDERS.has(p.id),
	);
	const byId: Record<string, CompiledAuthProvider> = Object.assign(
		Object.create(null),
		Object.fromEntries(providers.map(p => [p.id, p])),
	);
	const scheduledDisables = providers
		.flatMap(p => (p.disabled !== undefined && p.disabledFrom !== undefined ? [p.disabledFrom] : []))
		.sort((a, b) => a - b);
	authIndex = { providers, byId, scheduledDisables };
	return authIndex;
}

/** Every compiled auth provider in `/login` display order. */
export function authProviders(): readonly CompiledAuthProvider[] {
	return ensureAuth().providers;
}

/** The compiled auth policy for one provider id, if declared. */
export function authPolicyFor(provider: string): CompiledAuthProvider | undefined {
	const { byId } = ensureAuth();
	return Object.hasOwn(byId, provider) ? byId[provider] : undefined;
}

/**
 * Why `provider` is turned off (`disabled "<reason>"`): it offers no login and no credential reaches it.
 * A `from=` instant still ahead of `now` leaves it on.
 */
export function providerDisabledReason(provider: string, now?: number): string | undefined {
	const entry = authPolicyFor(provider);
	if (entry?.disabled === undefined) return undefined;
	if (entry.disabledFrom !== undefined && entry.disabledFrom > (now ?? Date.now())) return undefined;
	return entry.disabled;
}

/** How many scheduled disables (`disabled … from=`) are in effect at `now`; grows as each instant passes. */
export function scheduledDisablesInEffect(now = Date.now()): number {
	const { scheduledDisables } = ensureAuth();
	let count = 0;
	while (count < scheduledDisables.length && scheduledDisables[count] <= now) count++;
	return count;
}

/** When login pickers start offering `provider` (`listed-from "<instant>"`, Unix ms), if declared. */
export function providerListedFrom(provider: string): number | undefined {
	return authPolicyFor(provider)?.listedFrom;
}

/** The account risk a new login must accept first (`login-warning "<text>"`), if declared. */
export function providerLoginWarning(provider: string): string | undefined {
	return authPolicyFor(provider)?.loginWarning;
}
