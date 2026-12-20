import { afterEach, beforeEach } from "bun:test";

/** Clears `keys` from the environment before each test of the calling scope and restores them after. */
export function isolateEnv(keys: readonly string[]): void {
	let saved: (string | undefined)[] = [];
	beforeEach(() => {
		saved = keys.map(key => process.env[key]);
		for (const key of keys) delete process.env[key];
	});
	afterEach(() => {
		keys.forEach((key, i) => {
			const value = saved[i];
			if (value === undefined) delete process.env[key];
			else process.env[key] = value;
		});
	});
}
