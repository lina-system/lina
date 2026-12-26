import * as logger from "@lina-agent-runtime/utils/logger";

function proxyLogTarget(proxyUrl: string): string {
	try {
		return new URL(proxyUrl).host;
	} catch {
		return "<unparseable>";
	}
}

/** True for localhost, RFC1918, loopback, link-local, ULA, and cloud metadata hosts. */
export function isLocalOrMetadataHost(host: string): boolean {
	const lower = host.toLowerCase();
	if (lower === "localhost" || lower.endsWith(".localhost") || lower === "metadata.google.internal") return true;
	const ip = lower.replace(/^\[|\]$/g, "");
	const v4 = ip.match(/^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/);
	if (v4) {
		const a = Number(v4[1]);
		const b = Number(v4[2]);
		return (
			a === 127 ||
			a === 10 ||
			a === 0 ||
			(a === 169 && b === 254) ||
			(a === 192 && b === 168) ||
			(a === 172 && b >= 16 && b <= 31)
		);
	}
	return ip === "::1" || ip === "::" || /^fe[89ab][0-9a-f]:/.test(ip) || /^f[cd][0-9a-f]{2}:/.test(ip);
}

/** True if `urlObj` bypasses proxies via local/metadata checks or `NO_PROXY`. */
export function shouldBypassProxy(urlObj: URL): boolean {
	if (isLocalOrMetadataHost(urlObj.hostname)) return true;
	const noProxy = Bun.env.NO_PROXY || Bun.env.no_proxy;
	if (!noProxy) return false;
	const targetHost = urlObj.hostname.toLowerCase();
	const targetPort = urlObj.port || (urlObj.protocol === "https:" || urlObj.protocol === "wss:" ? "443" : "80");
	for (const rule of noProxy.split(/[,\s]+/)) {
		if (!rule) continue;
		if (rule === "*") return true;
		let ruleHost = rule.toLowerCase();
		let rulePort: string | undefined;
		if (ruleHost.includes("]:") || (!ruleHost.includes("]") && ruleHost.includes(":"))) {
			const colon = ruleHost.lastIndexOf(":");
			rulePort = ruleHost.slice(colon + 1);
			ruleHost = ruleHost.slice(0, colon);
		}
		ruleHost = ruleHost.replace(/^\[|\]$/g, "");
		if (rulePort && rulePort !== targetPort) continue;
		const clean = ruleHost.startsWith(".") ? ruleHost.slice(1) : ruleHost;
		const suffix = ruleHost.startsWith(".") ? ruleHost : `.${ruleHost}`;
		if (targetHost === clean || targetHost.endsWith(suffix)) return true;
	}
	return false;
}

const proxyCache = new Map<string, string | undefined>();
export function __resetProxyCache(): void {
	proxyCache.clear();
}

export function getProxyForProvider(provider: string): string | undefined {
	if (proxyCache.has(provider)) return proxyCache.get(provider);
	const envKey = `PI_PROXY_${provider.toUpperCase().replace(/[^A-Z0-9]/g, "_")}`;
	const value = Bun.env[envKey] || Bun.env.PI_PROXY;
	proxyCache.set(provider, value);
	logger.debug("provider proxy resolved", {
		provider,
		source: Bun.env[envKey] ? envKey : value ? "PI_PROXY" : "none",
		proxy: value ? proxyLogTarget(value) : undefined,
	});
	return value;
}

export function withProxyInit(
	input: string | URL | Request,
	init: RequestInit | undefined,
	proxyUrl: string | undefined,
): RequestInit | undefined {
	if (!proxyUrl || (init && (("unix" in init && init.unix) || ("proxy" in init && init.proxy)))) return init;
	let urlObj: URL;
	try {
		urlObj = input instanceof URL ? input : new URL(input instanceof Request ? input.url : input);
	} catch {
		return init;
	}
	if (shouldBypassProxy(urlObj)) {
		if (!isLocalOrMetadataHost(urlObj.hostname)) {
			logger.debug("proxy bypassed by NO_PROXY", {
				host: urlObj.host,
				noProxy: Bun.env.NO_PROXY || Bun.env.no_proxy,
			});
		}
		return init;
	}
	return { ...init, proxy: proxyUrl } as RequestInit & { proxy: string };
}
