/**
 * Resolve auth-broker connection configuration for the local omp client.
 *
 * This is a thin coding-agent wrapper around the shared resolver in
 * `@lina-agent-runtime/ai/auth-broker/discover` that preserves the process-lifetime
 * memoization expected by the CLI and injects the full `resolveConfigValue`
 * (including `!command` config indirection) from coding-agent's config layer.
 *
 * Precedence (highest first):
 *   1. `OMP_AUTH_BROKER_URL` / `OMP_AUTH_BROKER_TOKEN` env vars.
 *   2. `auth.broker.url` / `auth.broker.token` in `~/.omp/agent/config.yml`
 *      (hidden from the settings UI; `!command` resolution supported).
 *   3. Token file `~/.omp/auth-broker.token` (paired with URL from env or config).
 *
 * Returns null when no broker URL is configured — caller falls back to the
 * local SQLite store.
 *
 * Session discovery uses the already-loaded main config for the connection
 * and encryption, and effective Settings for account routing.
 */

import * as path from "node:path";
import {
	type AuthAccountPolicies,
	type AuthAccountPolicyConfig,
	type AuthStorageOptions,
	DEFAULT_USAGE_RESERVE_PCT,
} from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";
import { setUnpausedProviders } from "@lina-agent-runtime/ai/oauth";
import { getAgentDbPath, getAgentDir, logger } from "@lina-agent-runtime/utils";
import type { ModelRegistry } from "../config/model-registry";
import { combine, effectsSettings, type ScopeLike } from "../config/registry";
import { Settings } from "../config/settings";
import { AuthStorage } from "./auth-storage";

import {
	cfgAuthAccountPolicies,
	cfgOperatorUnpausedProviders,
	cfgUsageRefreshInterval,
	usageRefreshIntervalMs,
} from "../config/model-settings";
import { cfgRetryUsageReservePct } from "./settings";

export interface AuthBrokerClientConfig {
	url: string;
	token: string;
}

export function getAuthBrokerTokenFilePath(): string {
	return path.join(getAgentDir(), "..", "auth-broker.token");
}

function parseAuthAccountPolicies(value: unknown): AuthAccountPolicies {
	if (value === undefined) return [];
	if (!Array.isArray(value)) {
		throw new AIError.ConfigurationError("auth.accountPolicies must be an array");
	}
	return value.map((entry, index) => {
		const fieldPath = `auth.accountPolicies[${index}]`;
		if (entry === null || typeof entry !== "object" || Array.isArray(entry)) {
			throw new AIError.ConfigurationError(`${fieldPath} must be an object`);
		}
		const policy = entry as Record<string, unknown>;
		const unknownPolicyFields = Object.keys(policy).filter(
			key =>
				key !== "provider" &&
				key !== "account" &&
				key !== "priority" &&
				key !== "reservePct" &&
				key !== "reclaimAbovePct",
		);
		if (unknownPolicyFields.length > 0) {
			throw new AIError.ConfigurationError(`${fieldPath} has unknown fields: ${unknownPolicyFields.join(", ")}`);
		}
		const provider = policy.provider;
		if (typeof provider !== "string" || provider.length === 0) {
			throw new AIError.ConfigurationError(`${fieldPath}.provider must be a non-empty string`);
		}
		if (provider.trim() !== provider) {
			throw new AIError.ConfigurationError(`${fieldPath}.provider must not contain surrounding whitespace`);
		}
		if (policy.account === null || typeof policy.account !== "object" || Array.isArray(policy.account)) {
			throw new AIError.ConfigurationError(`${fieldPath}.account must be an object`);
		}
		const accountPath = `${fieldPath}.account`;
		const rawAccount = policy.account as Record<string, unknown>;
		const selectorFields = ["email", "accountId", "projectId", "orgId"] as const;
		const baseIdentityFields = ["email", "accountId", "projectId"] as const;
		const unknownAccountFields = Object.keys(rawAccount).filter(
			key => !selectorFields.includes(key as (typeof selectorFields)[number]),
		);
		if (unknownAccountFields.length > 0) {
			throw new AIError.ConfigurationError(`${accountPath} has unknown fields: ${unknownAccountFields.join(", ")}`);
		}
		for (const field of selectorFields) {
			const fieldValue = rawAccount[field];
			if (fieldValue !== undefined && (typeof fieldValue !== "string" || fieldValue.length === 0)) {
				throw new AIError.ConfigurationError(`${accountPath}.${field} must be a non-empty string`);
			}
		}
		if (!baseIdentityFields.some(field => rawAccount[field] !== undefined)) {
			throw new AIError.ConfigurationError(
				`${accountPath} must include at least one of email, accountId, or projectId`,
			);
		}
		if (policy.priority !== undefined && (typeof policy.priority !== "number" || !Number.isFinite(policy.priority))) {
			throw new AIError.ConfigurationError(`${fieldPath}.priority must be a finite number`);
		}
		if (
			policy.reservePct !== undefined &&
			(typeof policy.reservePct !== "number" ||
				!Number.isFinite(policy.reservePct) ||
				policy.reservePct < 0 ||
				policy.reservePct > 100)
		) {
			throw new AIError.ConfigurationError(`${fieldPath}.reservePct must be between 0 and 100`);
		}
		if (
			policy.reclaimAbovePct !== undefined &&
			(typeof policy.reclaimAbovePct !== "number" || !Number.isFinite(policy.reclaimAbovePct))
		) {
			throw new AIError.ConfigurationError(`${fieldPath}.reclaimAbovePct must be a finite number`);
		}
		return {
			provider,
			account: {
				...(typeof rawAccount.email === "string" ? { email: rawAccount.email } : {}),
				...(typeof rawAccount.accountId === "string" ? { accountId: rawAccount.accountId } : {}),
				...(typeof rawAccount.projectId === "string" ? { projectId: rawAccount.projectId } : {}),
				...(typeof rawAccount.orgId === "string" ? { orgId: rawAccount.orgId } : {}),
			},
			...(typeof policy.priority === "number" ? { priority: policy.priority } : {}),
			...(typeof policy.reservePct === "number" ? { reservePct: policy.reservePct } : {}),
			...(typeof policy.reclaimAbovePct === "number" ? { reclaimAbovePct: policy.reclaimAbovePct } : {}),
		};
	});
}

function parseUsageReservePct(value: unknown): number {
	const reservePct = value === undefined ? DEFAULT_USAGE_RESERVE_PCT : value;
	if (typeof reservePct !== "number" || !Number.isFinite(reservePct)) {
		throw new AIError.ConfigurationError("retry.usageReservePct must be a finite number");
	}
	return reservePct;
}

type AuthDiscoveryOptions = {
	sourceLabel?: string;
	accountPolicies?: AuthAccountPolicies;
	authStorageOptions?: Omit<AuthStorageOptions, "accountPolicies" | "configValueResolver" | "sourceLabel">;
};

/** Where auth discovery reads effective settings from; see {@link loadEffectiveAuthAccountPolicyConfig}. */
export interface EffectiveSettingsScope {
	/** Already-resolved settings; wins over every other source. */
	settings?: Settings;
	cwd?: string;
	agentDir?: string;
}

/**
 * Resolve the settings auth discovery must honor: the explicit instance, else the
 * global instance when it targets the same agent dir (and cwd, when given), else a
 * read-only load so `--config`/`PI_CONFIG_FILES`/project overlays still apply.
 */
export async function resolveEffectiveSettings({
	settings,
	cwd,
	agentDir = getAgentDir(),
}: EffectiveSettingsScope = {}): Promise<Settings> {
	if (settings) return settings;
	const current = await Settings.current;
	if (
		current &&
		current.getAgentDir() === path.normalize(agentDir) &&
		(cwd === undefined || current.getCwd() === path.normalize(cwd))
	) {
		return current;
	}
	return Settings.loadReadOnly({ cwd, agentDir });
}

export async function loadEffectiveAuthAccountPolicyConfig(
	scope: EffectiveSettingsScope = {},
): Promise<AuthAccountPolicyConfig> {
	const settings = await resolveEffectiveSettings(scope);
	return {
		accountPolicies: parseAuthAccountPolicies(cfgAuthAccountPolicies.get(settings)),
		defaultReservePct: parseUsageReservePct(cfgRetryUsageReservePct.get(settings)),
	};
}

export function resolveAuthBrokerConfig(): Promise<AuthBrokerClientConfig | null> {
	return Promise.resolve(null);
}

export async function credentialStoreLabel(_provider: string): Promise<string> {
	return getAgentDbPath();
}

/** Settings a long-lived auth storage follows (see {@link createAuthStorageSettingsSync}). */
const cfgAuthStorageSettings = combine({
	accountPolicies: cfgAuthAccountPolicies,
	usageReservePct: cfgRetryUsageReservePct,
	unpausedProviders: cfgOperatorUnpausedProviders,
	usageRefreshInterval: cfgUsageRefreshInterval,
});

/**
 * Applies the operator's `auth.unpausedProviders` (never a project layer's) to this process.
 * The pause set is process-wide: while a settings instance drives effects (`bindEffects`), its
 * effect owns it and other instances leave it alone. Commands that build auth storage from
 * read-only or resolved settings, with nothing bound, call this themselves, or the providers
 * stay paused there. Loaded credential pools refilter on their next read, so order does not matter.
 */
export function applyUnpausedProviders(settings: Settings): void {
	const owner = effectsSettings();
	if (owner !== undefined && owner !== settings) return;
	setUnpausedProviders(cfgOperatorUnpausedProviders.get(settings));
}

/** Live link between settings and a long-lived `AuthStorage`; see {@link createAuthStorageSettingsSync}. */
export interface AuthStorageSettingsSync {
	/** Resolves once every change delivered so far has been applied (or logged as failed). */
	settled(): Promise<void>;
	/** Stops following settings; session scopes stop on dispose without it. */
	stop(): void;
}

/**
 * Keeps a long-lived `authStorage` in step with the auth settings of `scope`:
 * - `auth.accountPolicies` / `retry.usageReservePct` re-apply account routing policy.
 * - `auth.unpausedProviders` (operator layers only) re-applies which paused providers are back
 *   on — loaded credential pools refilter on their next read — and refreshes `modelRegistry`'s
 *   catalog for each newly unpaused provider, as a login does.
 * - On main-config `auth.broker.url` / `auth.broker.token` edits, flush staged
 *   writes and resolve the connection from the adopted global layer. Project,
 *   `--config` and runtime layers never redirect credentials.
 *
 * Changes apply in order (broker, then policies, then paused providers within one change); a failing
 * change is logged and leaves the current configuration active.
 */
export function createAuthStorageSettingsSync(
	scope: ScopeLike,
	authStorage: AuthStorage,
	modelRegistry?: Pick<ModelRegistry, "refreshProvider">,
): AuthStorageSettingsSync {
	const settings = "settings" in scope ? scope.settings : scope;
	let pending: Promise<void> = Promise.resolve();

	const applyPolicies = async () => {
		try {
			authStorage.setAccountPolicies(await loadEffectiveAuthAccountPolicyConfig({ settings }));
		} catch (error) {
			logger.warn("Account policy change not applied; keeping the previous policy", { error: String(error) });
		}
	};

	const applyUnpaused = async (added: readonly string[]) => {
		applyUnpausedProviders(settings);
		if (!modelRegistry) return;
		try {
			await Promise.all(added.map(provider => modelRegistry.refreshProvider(provider, "online")));
		} catch (error) {
			logger.warn("Model list refresh after unpausing a provider failed", { error: String(error) });
		}
	};

	authStorage.usage.setRefreshInterval(usageRefreshIntervalMs(settings));
	const stopPolicies = cfgAuthStorageSettings.listen(settings, (next, previous) => {
		const policiesChanged =
			next.usageReservePct !== previous.usageReservePct ||
			!Bun.deepEquals(next.accountPolicies, previous.accountPolicies);
		const unpausedChanged = !Bun.deepEquals(next.unpausedProviders, previous.unpausedProviders);
		const unpausedAdded = next.unpausedProviders.filter(provider => !previous.unpausedProviders.includes(provider));
		if (next.usageRefreshInterval !== previous.usageRefreshInterval) {
			authStorage.usage.setRefreshInterval(usageRefreshIntervalMs(settings));
		}
		pending = pending.then(async () => {
			if (policiesChanged) await applyPolicies();
			if (unpausedChanged) await applyUnpaused(unpausedAdded);
		});
		return pending;
	});
	const stop = () => {
		stopPolicies();
	};
	if ("settings" in scope) scope.addDisposer?.(stop);
	return { settled: () => pending, stop };
}

export async function discoverAuthStorage(
	agentDir: string = getAgentDir(),
	options?: AuthDiscoveryOptions,
): Promise<AuthStorage> {
	return AuthStorage.create(getAgentDbPath(agentDir), {
		...options?.authStorageOptions,
		accountPolicies: options?.accountPolicies,
		sourceLabel: options?.sourceLabel,
	});
}

export async function discoverSessionAuthStorage(
	agentDir: string = getAgentDir(),
	options: AuthDiscoveryOptions & Omit<EffectiveSettingsScope, "agentDir"> = {},
): Promise<AuthStorage> {
	const { settings, cwd, ...discoveryOptions } = options;
	const effective = await resolveEffectiveSettings({ settings, cwd, agentDir });
	applyUnpausedProviders(effective);
	return discoverAuthStorage(agentDir, {
		...discoveryOptions,
		accountPolicies:
			discoveryOptions.accountPolicies ?? parseAuthAccountPolicies(cfgAuthAccountPolicies.get(effective)),
		authStorageOptions: {
			...discoveryOptions.authStorageOptions,
			defaultReservePct:
				discoveryOptions.authStorageOptions?.defaultReservePct ??
				parseUsageReservePct(cfgRetryUsageReservePct.get(effective)),
		},
	});
}

export async function describeAuthBrokerStartupError(_error: unknown): Promise<string | null> {
	return null;
}
