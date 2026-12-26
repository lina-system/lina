import { PROVIDER_REGISTRY } from "./registry";

let cachedPasteCode: ReadonlySet<string> | undefined;

function loadPasteCode(): ReadonlySet<string> {
	cachedPasteCode ??= new Set(PROVIDER_REGISTRY.filter(p => p.pasteCodeFlow).map(p => p.id));
	return cachedPasteCode;
}

/** Providers whose OAuth flow requires a pasted code/redirect URL, populated lazily. */
export const PASTE_CODE_LOGIN_PROVIDERS: ReadonlySet<string> = new Proxy(new Set<string>(), {
	get(_target, prop) {
		const set = loadPasteCode();
		const value = Reflect.get(set, prop, set);
		return typeof value === "function" ? value.bind(set) : value;
	},
});
