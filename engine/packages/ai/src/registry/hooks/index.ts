/**
 * Hook registry consulted by the login engines. Each domain file owns the
 * hooks its rule kind references; this module only merges them.
 */
import { ENV_HOOKS } from "./env";
import type { HookTables } from "./types";

// LINA has no provider login or refresh (#98): only the env hooks the registry still reads remain.
export const HOOKS: HookTables = {
	env: ENV_HOOKS,
	headers: {},
	value: {},
	login: {},
	refresh: {},
	signOut: {},
	afterExchange: {},
};

export type * from "./types";
