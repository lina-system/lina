import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import type { Provider } from "../types";
import { RETRY_AFTER_WINDOW_ID, resolveUsedFraction } from "../usage";
import type {
	CredentialRankingContext,
	CredentialRankingStrategy,
	UsageLimit,
	UsageLogger,
	UsageReport,
} from "../usage";
import type { UsageLimitBlock } from "./blocks";
import type { StoredCredential } from "./pool";
import type { OAuthAccountIdentity } from "./types";

export function usageReportMetadataValue(report: UsageReport, key: string): string | undefined {
	const value = report.metadata && typeof report.metadata === "object" ? report.metadata[key] : undefined;
	return typeof value === "string" ? value.trim() : undefined;
}

function scopeId(report: UsageReport, key: "accountId" | "projectId"): string | null | undefined {
	let id: string | undefined;
	for (const limit of report.limits) {
		const value = limit.scope[key]?.trim();
		if (!value) continue;
		// Null distinguishes conflicting scopes from a report supplying no scope ID.
		if (id !== undefined && id !== value) return null;
		id = value;
	}
	return id;
}

export const usageReportScopeAccountId = (report: UsageReport): string | undefined =>
	scopeId(report, "accountId") ?? undefined;

const MEMBER_ID_FIELDS = ["email", "accountId", "projectId"] as const;

/** Attribute usage only when every comparable member identifier agrees and at least one matches. */
export function matchesUsageAccount(
	report: UsageReport,
	account: OAuthAccountIdentity & { provider?: string },
	options?: { limit?: UsageLimit; allowMissingOrg?: boolean; allowOrgOnly?: boolean },
): boolean {
	if (account.provider !== undefined && report.provider !== account.provider) return false;
	const org = account.orgId?.trim().toLowerCase() || undefined;
	const reportOrg = usageReportMetadataValue(report, "orgId")?.toLowerCase() || undefined;
	if (org !== reportOrg && (!options?.allowMissingOrg || (org && reportOrg))) return false;
	let comparable = false;
	let hasMemberId = false;
	for (const field of MEMBER_ID_FIELDS) {
		const id = account[field]?.trim().toLowerCase();
		if (!id) continue;
		hasMemberId = true;
		let reportId = usageReportMetadataValue(report, field);
		if (!reportId && field === "accountId") reportId = usageReportMetadataValue(report, "account_id");
		if (!reportId && field !== "email") {
			const scoped = options?.limit ? options.limit.scope[field]?.trim() : scopeId(report, field);
			if (scoped === null) return false;
			reportId = scoped;
		}
		if (!reportId) continue;
		if (reportId.toLowerCase() !== id) return false;
		comparable = true;
	}
	return hasMemberId ? comparable : options?.allowOrgOnly === true && !!org && org === reportOrg;
}

function reportIdentifiers(report: UsageReport): string[] {
	const ids: string[] = [];
	const email = usageReportMetadataValue(report, "email");
	if (email) ids.push(`email:${email.toLowerCase()}`);
	if (authPolicyFor(report.provider)?.orgScopedIdentity === true) {
		if (!ids.length) {
			const accountId = usageReportMetadataValue(report, "accountId") ?? usageReportScopeAccountId(report);
			if (accountId) ids.push(`account:${accountId}`);
		}
		const orgId = usageReportMetadataValue(report, "orgId")?.toLowerCase();
		const prefix = orgId ? `${report.provider}:org:${orgId}` : report.provider;
		return orgId && !ids.length ? [prefix] : ids.map(id => `${prefix}${orgId ? "|" : ":"}${id.toLowerCase()}`);
	}
	const projectId = usageReportMetadataValue(report, "projectId") ?? scopeId(report, "projectId");
	if (projectId && !email) ids.push(`project:${projectId}`);
	for (const field of ["accountId", "account", "user", "username"] as const) {
		const val = usageReportMetadataValue(report, field);
		if (val) ids.push(`account:${val}`);
	}
	const scoped = usageReportScopeAccountId(report);
	if (scoped) ids.push(`account:${scoped}`);
	return ids.map(id => `${report.provider}:${id.toLowerCase()}`);
}

function mergeGroup(reports: UsageReport[]): UsageReport {
	if (reports.length === 1) return reports[0]!;
	const [base, ...rest] = [...reports].sort(
		(a, b) => b.limits.length - a.limits.length || (b.fetchedAt ?? 0) - (a.fetchedAt ?? 0),
	);
	const limits = [...base!.limits];
	const limitIds = new Set(limits.map(l => l.id));
	const meta: Record<string, unknown> = { ...base!.metadata };
	let fetchedAt = base!.fetchedAt;
	for (const report of rest) {
		fetchedAt = Math.max(fetchedAt, report.fetchedAt);
		for (const limit of report.limits) {
			if (!limitIds.has(limit.id)) {
				limitIds.add(limit.id);
				limits.push(limit);
			}
		}
		for (const [key, value] of Object.entries(report.metadata ?? {})) {
			if (meta[key] === undefined) meta[key] = value;
			else if (key === "credentialId" && value !== meta.credentialId) {
				const ids = new Set<number>(
					Array.isArray(meta.credentialIds)
						? (meta.credentialIds as number[])
						: typeof meta.credentialId === "number"
							? [meta.credentialId]
							: [],
				);
				if (typeof value === "number") ids.add(value);
				meta.credentialIds = [...ids].sort((a, b) => a - b);
			}
		}
	}
	return { ...base!, fetchedAt, limits, metadata: Object.keys(meta).length ? meta : undefined };
}

export function blockUsageReports(
	provider: Provider,
	accounts: readonly StoredCredential[],
	blocks: readonly UsageLimitBlock[],
	nowMs: number,
): UsageReport[] {
	if (!blocks.length) return [];
	const models = [...new Set(blocks.map(b => b.modelId ?? ""))];
	return accounts.map(({ id, credential }) => {
		const identity = credential.type === "oauth" ? credential : undefined;
		const metadata: Record<string, unknown> = { credentialId: id };
		for (const key of ["email", "accountId", "projectId", "orgId"] as const) {
			if (identity?.[key]) metadata[key] = identity[key];
		}
		return {
			provider,
			fetchedAt: nowMs,
			notes: ["From retry-after refusals: an account reads exhausted until the provider's stated reset."],
			metadata,
			limits: models.map(modelId => {
				const resetsAt = blocks.find(b => b.credentialId === id && (b.modelId ?? "") === modelId)?.blockedUntilMs;
				return {
					id: modelId ? `${RETRY_AFTER_WINDOW_ID}:${modelId}` : RETRY_AFTER_WINDOW_ID,
					label: modelId || "Usage limit",
					scope: {
						provider,
						...(identity?.accountId ? { accountId: identity.accountId } : {}),
						...(modelId ? { modelId } : {}),
					},
					window: {
						id: RETRY_AFTER_WINDOW_ID,
						label: "Retry-after",
						...(resetsAt === undefined ? {} : { resetsAt }),
					},
					amount: { usedFraction: resetsAt === undefined ? 0 : 1, unit: "unknown" },
					status: resetsAt === undefined ? "ok" : "exhausted",
				};
			}),
		};
	});
}

export function dedupeUsageReports(reports: UsageReport[], logger?: UsageLogger): UsageReport[] {
	const groups: UsageReport[][] = [];
	const byId = new Map<string, number>();
	for (const report of reports) {
		const ids = reportIdentifiers(report);
		let idx = ids.map(id => byId.get(id)).find(i => i !== undefined);
		if (idx === undefined) {
			idx = groups.length;
			groups.push([]);
		}
		groups[idx]!.push(report);
		for (const id of ids) byId.set(id, idx);
	}
	const deduped = groups.map(mergeGroup);
	if (deduped.length !== reports.length)
		logger?.debug("Usage reports deduped", { before: reports.length, after: deduped.length });
	return deduped;
}

export function isUsageLimitExhausted(limit: UsageLimit): boolean {
	if (limit.status !== undefined && limit.status !== "unknown") return limit.status === "exhausted";
	const a = limit.amount;
	return (
		(a.usedFraction !== undefined && a.usedFraction >= 1) ||
		(a.remainingFraction !== undefined && a.remainingFraction <= 0) ||
		(a.used !== undefined && a.limit !== undefined && a.used >= a.limit) ||
		(a.remaining !== undefined && a.remaining <= 0) ||
		(a.unit === "percent" && a.used !== undefined && a.used >= 100)
	);
}

export const scopedUsageLimits = (
	strategy: CredentialRankingStrategy,
	report: UsageReport,
	context: CredentialRankingContext,
): UsageLimit[] => strategy.scopeLimits?.(report, context) ?? report.limits;

export const isUsageLimitReached = (limits: UsageLimit[]): boolean => limits.some(isUsageLimitExhausted);

export const windowResetAt = (window: UsageLimit["window"]): number | undefined =>
	typeof window?.resetsAt === "number" && Number.isFinite(window.resetsAt) ? window.resetsAt : undefined;

export function usageResetAtMs(limits: UsageLimit[], nowMs: number): number | undefined {
	const resets = limits
		.filter(isUsageLimitExhausted)
		.map(l => l.window?.resetsAt)
		.filter((r): r is number => r !== undefined && r > nowMs);
	return resets.length ? Math.max(...resets) : undefined;
}

export function normalizeUsageFraction(limit: UsageLimit | undefined): number {
	const f = limit?.amount.usedFraction;
	return typeof f === "number" && Number.isFinite(f) ? Math.min(Math.max(f, 0), 1) : 0.5;
}

export function reserveUsageLimits(
	strategy: CredentialRankingStrategy | undefined,
	report: UsageReport,
	ctx: CredentialRankingContext,
): UsageLimit[] {
	if (strategy) return strategy.scopeLimitsForReserve?.(report, ctx) ?? scopedUsageLimits(strategy, report, ctx);
	return report.limits.filter(
		l => l.scope.modelId === undefined || ctx.modelId === undefined || l.scope.modelId === ctx.modelId,
	);
}

export function remainingUsageFraction(
	strategy: CredentialRankingStrategy | undefined,
	report: UsageReport | null,
	ctx: CredentialRankingContext,
	nowMs: number,
): number | undefined {
	if (!report) return undefined;
	const used = reserveUsageLimits(strategy, report, ctx)
		.filter(
			l => l.window?.resetsAt === undefined || l.window.resetsAt > nowMs || report.fetchedAt >= l.window.resetsAt,
		)
		.map(resolveUsedFraction)
		.filter((f): f is number => f !== undefined);
	return used.length ? Math.max(0, 1 - Math.max(...used)) : undefined;
}

export function windowRequiredDrain(limit: UsageLimit | undefined, nowMs: number, fallbackDurationMs: number): number {
	const headroom = 1 - normalizeUsageFraction(limit);
	if (headroom <= 0) return 0;
	const resetAt = windowResetAt(limit?.window);
	const durationMs = limit?.window?.durationMs ?? fallbackDurationMs;
	let remainingMs = resetAt === undefined ? durationMs : resetAt - nowMs;
	if (Number.isFinite(durationMs) && durationMs > 0) remainingMs = Math.min(remainingMs, durationMs);
	// Floor at one minute so a stale reset cannot produce an unbounded urgency score.
	return headroom / (Math.max(remainingMs, 60_000) / 3_600_000);
}
