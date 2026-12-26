import { logger } from "@lina-agent-runtime/utils";
import { LRUCache } from "@lina-agent-runtime/utils/lru";
import { getEnvApiKey } from "../env-api-key";
import type { KeyOverrides } from "./cascade";
import type { CredentialPool } from "./pool";
import { resolveCredentialIdentityKey } from "./sqlite-credential-store";
import type { AuthCredentialStore } from "./store";
import type { AuthCredential, OAuthCredential, SessionRestrictionLease, SessionsApi } from "./types";

const SESSION_STICKY_CACHE_PREFIX = "session:sticky:";
const SESSION_STICKY_TTL_SEC = 30 * 24 * 60 * 60;
const SESSION_STICKY_PERSIST_INTERVAL_MS = 60_000;
const MAX_SESSIONS_PER_PROVIDER = 256;

export type SessionCredential = {
	type: AuthCredential["type"];
	index: number;
	credentialId?: number;
	lastUsedAtMs?: number;
	explicit?: true;
	readonly pinGeneration?: string;
};

type SessionRestriction = { readonly allowed: ReadonlySet<string>; readonly lease: SessionRestrictionLease };
export type SessionRestrictions = Map<string, Map<string, SessionRestriction>>;

type PersistedEntry = { sig: string; at: number };

/** Session -> credential affinity (pins), persisted in the store cache. */
export class SessionAffinity implements SessionsApi {
	#live = new Map<string, LRUCache<string, SessionCredential>>();
	#persisted = new Map<string, LRUCache<string, PersistedEntry>>();
	readonly #store: AuthCredentialStore;
	readonly #pool: CredentialPool;
	readonly #overrides: KeyOverrides;
	readonly #restrictions: SessionRestrictions;

	constructor(
		store: AuthCredentialStore,
		pool: CredentialPool,
		overrides: KeyOverrides,
		restrictions: SessionRestrictions,
	) {
		this.#store = store;
		this.#pool = pool;
		this.#overrides = overrides;
		this.#restrictions = restrictions;
	}

	restrict(provider: string, sessionId: string, identityKeys: readonly string[]): SessionRestrictionLease {
		if (!provider || !sessionId) throw new Error("sessions.restrict requires a provider and a session id");
		const lease = Symbol("sessions.restrict");
		const sessions = this.#restrictions.get(provider) ?? new Map<string, SessionRestriction>();
		sessions.set(sessionId, { allowed: new Set(identityKeys), lease });
		this.#restrictions.set(provider, sessions);
		return lease;
	}

	unrestrict(provider: string, sessionId: string, lease: SessionRestrictionLease): void {
		const sessions = this.#restrictions.get(provider);
		if (sessions?.get(sessionId)?.lease !== lease) return;
		sessions.delete(sessionId);
		if (!sessions.size) this.#restrictions.delete(provider);
	}

	isRestricted(provider: string, sessionId: string | undefined): boolean {
		return sessionId !== undefined && this.#restrictions.get(provider)?.has(sessionId) === true;
	}

	allows(provider: string, sessionId: string | undefined, credential: AuthCredential): boolean {
		const allowed = sessionId === undefined ? undefined : this.#restrictions.get(provider)?.get(sessionId)?.allowed;
		if (!allowed) return true;
		if (credential.type !== "oauth") return false;
		const key = resolveCredentialIdentityKey(provider, credential);
		return key !== null && allowed.has(key);
	}

	#permits(provider: string, sessionId: string, index: number): boolean {
		if (!this.isRestricted(provider, sessionId)) return true;
		const cred = this.#pool.credentials(provider)[index];
		return cred !== undefined && this.allows(provider, sessionId, cred);
	}

	permits(provider: string, sessionId: string, credentialId: number): boolean {
		if (!this.isRestricted(provider, sessionId)) return true;
		const entry = this.#pool.entries(provider).find(c => c.id === credentialId);
		return entry !== undefined && this.allows(provider, sessionId, entry.credential);
	}

	static #cacheFor<V>(maps: Map<string, LRUCache<string, V>>, provider: string): LRUCache<string, V> {
		let cache = maps.get(provider);
		if (!cache) {
			cache = new LRUCache<string, V>({ max: MAX_SESSIONS_PER_PROVIDER });
			maps.set(provider, cache);
		}
		return cache;
	}

	#resolveRowIndex(provider: string, credentialId: number, type: AuthCredential["type"]): number {
		const stored = this.#pool.entries(provider);
		const index = stored.findIndex(e => e.id === credentialId);
		return index !== -1 && stored[index]?.credential.type === type ? index : -1;
	}

	clearProvider(provider: string): void {
		this.#live.delete(provider);
		this.#persisted.delete(provider);
		try {
			this.#store.deleteCachePrefix?.(`${SESSION_STICKY_CACHE_PREFIX}${provider}:`);
		} catch (err) {
			logger.debug("Failed to clear provider session sticky credentials", { err });
		}
	}

	forget(provider: string, sessionId: string): void {
		this.#live.get(provider)?.delete(sessionId);
	}

	record(
		provider: string,
		sessionId: string | undefined,
		type: AuthCredential["type"],
		index: number,
		lastUsedAtMs?: number,
		explicit = false,
	): void {
		if (!sessionId || !this.#permits(provider, sessionId, index)) return;
		const nowMs = lastUsedAtMs ?? Date.now();
		const credentialId = this.#pool.entries(provider)[index]?.id;
		const live = SessionAffinity.#cacheFor(this.#live, provider);
		const prev = live.get(sessionId);
		const same =
			prev?.type === type &&
			(credentialId !== undefined ? prev.credentialId === credentialId : prev.index === index);
		const isExplicit = explicit || (same && prev?.explicit === true);
		const pinGeneration = explicit ? crypto.randomUUID() : isExplicit ? prev?.pinGeneration : undefined;
		const value: SessionCredential = {
			type,
			index,
			credentialId,
			lastUsedAtMs: nowMs,
			...(isExplicit ? { explicit: true as const } : {}),
			...(pinGeneration === undefined ? {} : { pinGeneration }),
		};
		live.set(sessionId, value);
		if (credentialId === undefined) return;
		const cacheKey = `${SESSION_STICKY_CACHE_PREFIX}${provider}:${sessionId}`;
		const sig = `${type}:${credentialId}:${isExplicit}:${pinGeneration ?? ""}`;
		const persisted = SessionAffinity.#cacheFor(this.#persisted, provider);
		const prevP = persisted.get(sessionId);
		if (prevP?.sig === sig && Math.abs(nowMs - prevP.at) < SESSION_STICKY_PERSIST_INTERVAL_MS) return;
		try {
			this.#store.setCache(cacheKey, JSON.stringify(value), Math.floor(nowMs / 1000) + SESSION_STICKY_TTL_SEC);
			persisted.set(sessionId, { sig, at: nowMs });
		} catch (err) {
			persisted.delete(sessionId);
			logger.debug("Failed to persist session sticky credential", { err });
		}
	}

	recordSelection(
		provider: string,
		sessionId: string | undefined,
		type: AuthCredential["type"],
		index: number,
		basis: SessionCredential | undefined,
	): void {
		if (!sessionId) return;
		const current = this.get(provider, sessionId);
		if (
			!(current?.explicit === true && (basis?.explicit !== true || current.pinGeneration !== basis.pinGeneration))
		) {
			this.record(provider, sessionId, type, index);
		}
	}

	get(provider: string, sessionId: string | undefined): SessionCredential | undefined {
		if (!sessionId) return undefined;
		const live = this.#live.get(provider)?.get(sessionId);
		let val = live;
		const cacheKey = `${SESSION_STICKY_CACHE_PREFIX}${provider}:${sessionId}`;
		if (live) {
			if (live.credentialId !== undefined) {
				const idx = this.#resolveRowIndex(provider, live.credentialId, live.type);
				if (idx === -1) {
					this.#live.get(provider)?.delete(sessionId);
					return undefined;
				}
				live.index = idx;
			}
		} else {
			try {
				const raw = this.#store.getCache(cacheKey);
				if (!raw) return undefined;
				const parsed = JSON.parse(raw) as SessionCredential;
				const idx =
					parsed.credentialId === undefined
						? -1
						: this.#resolveRowIndex(provider, parsed.credentialId, parsed.type);
				if (idx === -1) {
					this.#persisted.get(provider)?.delete(sessionId);
					this.#store.setCache(cacheKey, "", 0);
					return undefined;
				}
				val = {
					type: parsed.type,
					index: idx,
					credentialId: parsed.credentialId,
					lastUsedAtMs: parsed.lastUsedAtMs,
					...(parsed.explicit === true ? { explicit: true } : {}),
					...(parsed.pinGeneration === undefined ? {} : { pinGeneration: parsed.pinGeneration }),
				};
				if (typeof parsed.lastUsedAtMs === "number") {
					SessionAffinity.#cacheFor(this.#persisted, provider).set(sessionId, {
						sig: `${parsed.type}:${parsed.credentialId}:${parsed.explicit === true}:${parsed.pinGeneration ?? ""}`,
						at: parsed.lastUsedAtMs,
					});
				}
				SessionAffinity.#cacheFor(this.#live, provider).set(sessionId, val);
			} catch (err) {
				logger.debug("Failed to read session sticky credential", { err });
				return undefined;
			}
		}
		return val && this.#permits(provider, sessionId, val.index) ? val : undefined;
	}

	sticky(provider: string, sessionId: string | undefined): SessionCredential | undefined {
		const pin = this.get(provider, sessionId);
		if (!pin) return undefined;
		const restricted = this.isRestricted(provider, sessionId);
		return this.#overrides.suppressesOAuth(provider, restricted) || (!restricted && getEnvApiKey(provider))
			? undefined
			: pin;
	}

	clear(provider: string, sessionId: string | undefined): void {
		if (!sessionId) return;
		const live = this.#live.get(provider);
		live?.delete(sessionId);
		if (live?.size === 0) this.#live.delete(provider);
		this.#persisted.get(provider)?.delete(sessionId);
		try {
			this.#store.setCache(`${SESSION_STICKY_CACHE_PREFIX}${provider}:${sessionId}`, "", 0);
		} catch (err) {
			logger.debug("Failed to clear session sticky credential", { err });
		}
	}

	activeOAuth(provider: string, sessionId?: string): OAuthCredential | undefined {
		const all = this.#pool.credentials(provider);
		const oauth = all.filter((c): c is OAuthCredential => c.type === "oauth" && this.allows(provider, sessionId, c));
		if (!oauth.length) return undefined;
		const restricted = this.isRestricted(provider, sessionId);
		if (this.#overrides.suppressesOAuth(provider, restricted)) return undefined;
		const pref = this.get(provider, sessionId);
		if (pref !== undefined && pref.type !== "oauth") return undefined;
		if (!restricted && !pref && getEnvApiKey(provider)) return undefined;
		const sticky = pref?.type === "oauth" ? all[pref.index] : undefined;
		return sticky?.type === "oauth" ? sticky : oauth[0];
	}

	pin(provider: string, sessionId: string, credentialId: number, options?: { restoredAtMs?: number }): boolean {
		if (!sessionId || this.#overrides.suppressesOAuth(provider, this.isRestricted(provider, sessionId))) return false;
		const stored = this.#pool.entries(provider);
		const index = stored.findIndex(e => e.id === credentialId);
		const target = stored[index];
		if (target?.credential.type !== "oauth" || !this.allows(provider, sessionId, target.credential)) return false;
		this.record(provider, sessionId, "oauth", index, options?.restoredAtMs, options?.restoredAtMs === undefined);
		return true;
	}

	inherit(
		sourceSessionId: string,
		targetSessionId: string,
		include?: (provider: string, explicit: boolean) => boolean,
	): number {
		if (!sourceSessionId || !targetSessionId || sourceSessionId === targetSessionId) return 0;
		let inherited = 0;
		for (const provider of this.#pool.providers()) {
			const c = this.get(provider, sourceSessionId);
			if (
				!c ||
				!this.#permits(provider, targetSessionId, c.index) ||
				(include && !include(provider, c.explicit === true))
			)
				continue;
			this.record(provider, targetSessionId, c.type, c.index, c.lastUsedAtMs, c.explicit === true);
			inherited++;
		}
		return inherited;
	}

	release(provider: string, sessionId: string): boolean {
		if (!this.get(provider, sessionId)) return false;
		this.clear(provider, sessionId);
		return true;
	}
}
