import type { Model } from "@lina-agent-runtime/ai";
import type { Effort } from "@lina-agent-runtime/catalog/effort";
import { type ModelSpeed, parseModelSpeed } from "../config/service-tier";
import { AUTO_THINKING, parseEffort } from "../thinking/levels";

/** Whitespace-delimited token; groups are leading delimiter and selector. Reset lastIndex before reuse. */
export const MODEL_MENTION_RE = /(^|\s)\^([^\s^]+)(?=\s|$)/g;

/**
 * Resolve a whitespace-delimited mention while preserving prose punctuation.
 * Full selectors win, including ids that themselves end in punctuation.
 */
export function resolveModelMentionToken<T>(
	token: string,
	resolve: (selector: string) => T | undefined,
	isKnown?: (selector: string) => boolean,
): { value: T; suffix: string } | undefined {
	const value = resolve(token);
	if (value !== undefined) return { value, suffix: "" };
	// A known exact selector whose chip label is taken must stay literal;
	// stripping punctuation here would collapse a different model's chip.
	if (isKnown?.(token)) return undefined;
	let end = token.length;
	while (end > 0 && ".,;:!?".includes(token[end - 1]!)) {
		end--;
		const selector = token.slice(0, end);
		const resolved = resolve(selector);
		if (resolved !== undefined) return { value: resolved, suffix: token.slice(end) };
	}
	return undefined;
}

/** Submitted mention; groups are agent pseudonym and display name (accepts `<MDL id="1" …/>` and legacy `<model …/>`). */
export const MODEL_MENTION_TAG_RE = /<(?:MDL|model)(?:\s+id="[1-9]\d*")?\s+agent="(m\d+)"\s+name="([^"]*)"\/>/g;

/** Effort and speed a mention tags onto its model. */
export interface ModelMentionModifiers {
	effort?: Effort;
	speed?: ModelSpeed;
}

/** One `:<segment>` of a mention selector: an effort (`auto` leaves it unset) or a speed. */
export type ModelMentionModifier = { kind: "effort"; effort?: Effort } | { kind: "speed"; speed: ModelSpeed };

/** The effort or speed a selector segment names; the two vocabularies never share a spelling. */
export function parseModelMentionModifier(segment: string): ModelMentionModifier | undefined {
	if (segment === AUTO_THINKING) return { kind: "effort" };
	const effort = parseEffort(segment);
	if (effort) return { kind: "effort", effort };
	const speed = parseModelSpeed(segment);
	return speed ? { kind: "speed", speed } : undefined;
}

/** Append modifiers in canonical order: `provider/id[:<effort>][:<speed>]`. */
export function withMentionModifiers(selector: string, { effort, speed }: ModelMentionModifiers): string {
	let out = selector;
	if (effort) out += `:${effort}`;
	if (speed) out += `:${speed}`;
	return out;
}

/** A user-tagged model usable as a subagent pseudonym on the current session branch. */
export interface ModelMention {
	agent: string;
	/** Canonical selector: `provider/id`, then `:<effort>` and `:<speed>` when the tag names them. */
	selector: string;
	name: string;
	/** Initial effort from the tag's `:<level>` suffix; absent keeps the agent's default policy. */
	thinkingLevel?: Effort;
	/** Speed from the tag's `:<speed>` suffix; absent keeps the subagent service-tier settings. */
	speed?: ModelSpeed;
}

/** Model selector a mention's subagent resolves: the canonical selector without `:<speed>`, which sets its tier instead. */
export function mentionDispatchSelector({ selector, speed }: Pick<ModelMention, "selector" | "speed">): string {
	return speed ? selector.slice(0, -speed.length - 1) : selector;
}

/** Use the catalog display name, without quotes, or the id when the name is empty. */
export function modelMentionDisplayName(model: Model): string {
	return (model.name.trim() || model.id).replaceAll('"', "");
}

/** Display name of a mention, naming the tagged effort and speed so tags of one model stay distinct. */
export function modelMentionName(displayName: string, { effort, speed }: ModelMentionModifiers): string {
	let name = displayName;
	if (effort) name += ` · ${effort}`;
	if (speed) name += ` · ${speed}`;
	return name;
}
