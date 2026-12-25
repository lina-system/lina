import type { KeepText } from "../../src/session/artifacts";

/** A host that keeps each text by itself, as `one` answers it. */
export const each =
	(one: (text: string, files?: readonly string[]) => Promise<string | undefined>): KeepText =>
	async (texts, files) => {
		const kept = await Promise.all(texts.map(text => one(text, files)));
		return kept.some(text => text === undefined) ? undefined : (kept as string[]);
	};
