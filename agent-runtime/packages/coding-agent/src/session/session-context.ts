import type { AgentMessage } from "@lina-agent-runtime/agent-core";
import {
	canReplayRemoteCompaction,
	getAnthropicCompactionPayload,
	isTurnStartEntry,
} from "@lina-agent-runtime/agent-core/compaction";
import {
	coerceServiceTierByFamily,
	type Model,
	type OpenAIResponsesHistoryPayload,
	type ServiceTierByFamily,
} from "@lina-agent-runtime/ai";
import { isRecord } from "@lina-agent-runtime/utils";
import { CONTEXT_NOTES_ENTRY_TYPE, getContextNotes, renderContextNotes } from "./context-notes";
import {
	createBranchSummaryMessage,
	createCompactionSummaryMessage,
	createCustomMessage,
	INTERRUPTED_THINKING_MESSAGE_TYPE,
	isEmptyErrorTurn,
	liveVoiceScopeChange,
	PLAN_MODE_CONTEXT_MESSAGE_TYPE,
	PREWALK_PLAN_MESSAGE_TYPE,
	REWIND_REPORT_MESSAGE_TYPE,
	VIBE_MODE_CONTEXT_MESSAGE_TYPE,
} from "./messages";
import {
	type CompactionEntry,
	type CustomMessageEntry,
	EPHEMERAL_MODEL_CHANGE_ROLE,
	resolveSessionLeafId,
	type SessionEntry,
	type SessionMessageEntry,
} from "./session-entries";
import { customMessageEntryMessage, isUserRequestEntry } from "./transcript/transcript-entry";

const SUPERSEDED_COMPACTION_SUMMARY = "[Superseded compaction summary elided after a newer compaction]";
const SUPERSEDED_COMPACTION_SHORT_SUMMARY = "Superseded compaction elided";

function isRolloverRequestEntry(entry: SessionEntry): boolean {
	return (
		isUserRequestEntry(entry) ||
		(entry.type === "custom_message" &&
			entry.customType === "irc:incoming" &&
			isRecord(entry.details) &&
			entry.details.fromParent === true)
	);
}

export interface SessionContext {
	messages: AgentMessage[];
	thinkingLevel?: string;
	configuredThinkingLevel?: string;
	serviceTier?: ServiceTierByFamily;
	models: Record<string, string>;
	injectedTtsrRules: string[];
	mode: string;
	modeData?: Record<string, unknown>;
	cacheMissExplainedAt?: boolean[];
	nextCacheMissExplained?: boolean;
}

export interface BuildSessionContextOptions {
	transcript?: boolean;
	collapseCompactedHistory?: boolean;
	inFlightToolCallIds?: ReadonlySet<string>;
	model?: Model;
}

export interface TranscriptSessionContextOptions extends Pick<BuildSessionContextOptions, "collapseCompactedHistory"> {
	keepInFlightToolCalls?: boolean;
}

export interface StrippedToolCallsMarker {
	strippedToolCalls?: number;
}

/** Lists session model strings to try when restoring, in fallback order. */
export function getRestorableSessionModels(
	models: Readonly<Record<string, string>>,
	lastModelChangeRole: string | undefined,
): string[] {
	const defaultModel = models.default;
	if (
		!lastModelChangeRole ||
		lastModelChangeRole === "default" ||
		lastModelChangeRole === EPHEMERAL_MODEL_CHANGE_ROLE
	) {
		return defaultModel ? [defaultModel] : [];
	}
	const roleModel = models[lastModelChangeRole];
	if (!roleModel) return defaultModel ? [defaultModel] : [];
	return !defaultModel || roleModel === defaultModel ? [roleModel] : [roleModel, defaultModel];
}

export function getLatestCompactionEntry(entries: readonly SessionEntry[]): CompactionEntry | null {
	for (let i = entries.length - 1; i >= 0; i--) {
		if (entries[i].type === "compaction") return entries[i] as CompactionEntry;
	}
	return null;
}

export function getOpenAiRemoteCompactionPayload(
	compaction: Pick<CompactionEntry, "preserveData"> | null | undefined,
): OpenAIResponsesHistoryPayload | undefined {
	const candidate = compaction?.preserveData?.openaiRemoteCompaction;
	if (!isRecord(candidate) || typeof candidate.provider !== "string" || candidate.provider.length === 0) {
		return undefined;
	}
	if (!Array.isArray(candidate.replacementHistory) || !candidate.replacementHistory.every(isRecord)) return undefined;
	return { type: "openaiResponsesHistory", provider: candidate.provider, items: candidate.replacementHistory };
}

export function isTranscriptEntry(entry: SessionEntry): entry is SessionMessageEntry | CustomMessageEntry {
	return entry.type === "message" || entry.type === "custom_message";
}

export function getReadableCompactionEntry(
	path: readonly SessionEntry[],
	model: Model | undefined,
): CompactionEntry | null {
	for (let i = path.length - 1; i >= 0; i--) {
		const entry = path[i];
		if (entry.type === "compaction" && (!model || canReplayRemoteCompaction(entry.preserveData, model))) {
			return entry;
		}
	}
	return null;
}

function emptySessionContext(): SessionContext {
	return {
		messages: [],
		thinkingLevel: "off",
		serviceTier: undefined,
		models: {},
		injectedTtsrRules: [],
		mode: "none",
	};
}

/**
 * Build session context from an already-ordered root-to-leaf path, avoiding a
 * redundant leaf-to-root walk and `Set` allocation when the caller holds `branchView()`.
 */
export function buildSessionContextFromPath(
	path: readonly SessionEntry[],
	options?: BuildSessionContextOptions,
): SessionContext {
	if (path.length === 0) return emptySessionContext();
	const transcript = options?.transcript === true;
	let thinkingLevel: string | undefined = "off";
	let configuredThinkingLevel: string | undefined;
	let serviceTier: ServiceTierByFamily | undefined;
	const models: Record<string, string> = {};
	let compaction: CompactionEntry | null = null;
	let compactionIdx = -1;
	let resetBoundaryIdx = -1;
	let injectedTtsrRulesSet: Set<string> | undefined;
	let mode = "none";
	let modeData: Record<string, unknown> | undefined;
	// Once an explicit default model_change appears, assistant-message inference
	// must not overwrite it (temporary fallbacks or server downgrades, #849).
	let hasExplicitDefaultModel = false;
	let preFallbackThinking: { thinkingLevel: string | undefined; configured: string | undefined } | undefined;
	let thinkingFromFallbackHop = false;
	let hasThinkingEntry = false;
	let hasAssistantToolCall = false;
	let hasErrorOrAbort = false;
	let rewindSummaryIds: Set<string> | undefined;
	let previous: SessionEntry | undefined;

	for (let i = 0; i < path.length; i++) {
		const entry = path[i];
		switch (entry.type) {
			// Track whether an explicit `model_change` with role="default" has been seen on
			// this path: once recorded, later assistant-message inference (temporary fallbacks
			// or server downgrades) must not overwrite the user's pick on resume (#849).
			// Similarly, snapshot pre-fallback thinking before an ephemeral retry-fallback hop.
			case "thinking_level_change":
				thinkingLevel = entry.thinkingLevel ?? "off";
				configuredThinkingLevel = entry.configured ?? entry.thinkingLevel ?? undefined;
				hasThinkingEntry = true;
				thinkingFromFallbackHop = previous?.type === "model_change" && previous.resolvedModelIsFallback === true;
				break;
			case "model_change":
				if (entry.resolvedModelIsFallback !== true) preFallbackThinking = undefined;
				else if (!preFallbackThinking && hasThinkingEntry) {
					preFallbackThinking = { thinkingLevel, configured: configuredThinkingLevel };
				}
				if (entry.model) {
					const role = entry.role ?? "default";
					models[role] = entry.model;
					if (role === "default") hasExplicitDefaultModel = true;
				}
				break;
			case "service_tier_change":
				serviceTier = coerceServiceTierByFamily(entry.serviceTier);
				break;
			case "message":
				if (entry.message.role === "assistant") {
					// Legacy fallback: infer default model only before an explicit default model_change.
					// Claude Code's synthetic API errors retain a placeholder model, not a real selection.
					if (!hasExplicitDefaultModel && entry.message.model !== "<synthetic>") {
						models.default = `${entry.message.provider}/${entry.message.model}`;
					}
					if (
						!hasErrorOrAbort &&
						(entry.message.stopReason === "aborted" || entry.message.stopReason === "error")
					) {
						hasErrorOrAbort = true;
					}
					if (!hasAssistantToolCall && entry.message.content.some(b => b.type === "toolCall")) {
						hasAssistantToolCall = true;
					}
				}
				break;
			case "compaction":
				compaction = entry;
				compactionIdx = i;
				break;
			case "reset_boundary":
				resetBoundaryIdx = i;
				break;
			case "ttsr_injection":
				injectedTtsrRulesSet ??= new Set();
				for (const ruleName of entry.injectedRules) injectedTtsrRulesSet.add(ruleName);
				break;
			case "mode_change":
				// A recorded plan pause already restored the normal tools and model.
				mode = entry.mode === "plan_paused" ? "none" : entry.mode;
				modeData = entry.data;
				break;
			case "custom_message":
				// A rewind persists its report twice (branch_summary for display, rewind-report
				// message for the model); keep only the latter in model context so it sends once.
				if (!transcript && entry.customType === REWIND_REPORT_MESSAGE_TYPE && previous?.type === "branch_summary") {
					(rewindSummaryIds ??= new Set()).add(previous.id);
				}
				break;
		}
		previous = entry;
	}
	if (preFallbackThinking && thinkingFromFallbackHop) {
		thinkingLevel = preFallbackThinking.thinkingLevel;
		configuredThinkingLevel = preFallbackThinking.configured;
	}
	if (options?.model && !transcript) {
		compaction = getReadableCompactionEntry(path, options.model);
		compactionIdx = compaction ? path.indexOf(compaction) : -1;
	}

	const messages: AgentMessage[] = [];
	const cacheMissExplainedAt: boolean[] = [];
	let pendingReset = false;
	let currentMode = "none";
	let lastAssistantModel: string | undefined;

	const handleEntryResetTracking = (entry: SessionEntry): void => {
		if (!transcript) return;
		if (entry.type === "compaction" || entry.type === "model_change") {
			pendingReset = true;
		} else if (entry.type === "mode_change") {
			if ((entry.mode === "plan") !== (currentMode === "plan")) pendingReset = true;
			currentMode = entry.mode;
		}
	};

	const trackMessageCacheState = (msg: AgentMessage): boolean => {
		if (msg.role !== "assistant") return false;
		const currentModel = `${msg.provider}/${msg.model}`;
		const explained = pendingReset || (lastAssistantModel !== undefined && lastAssistantModel !== currentModel);
		lastAssistantModel = currentModel;
		pendingReset = false;
		return explained;
	};

	const pushMessage = (msg: AgentMessage): void => {
		messages.push(msg);
		if (transcript) cacheMissExplainedAt.push(trackMessageCacheState(msg));
	};

	const notes = transcript ? undefined : getContextNotes(path);
	let notesAt: number | undefined;

	const appendMessage = (entry: SessionEntry): void => {
		if (notes && entry.id === notes.entryId) notesAt = messages.length;
		handleEntryResetTracking(entry);
		if (entry.type === "message") {
			if (
				!transcript &&
				entry.message.role === "assistant" &&
				(entry.message.retryRecovery || isEmptyErrorTurn(entry.message))
			) {
				return;
			}
			pushMessage(entry.message);
		} else if (entry.type === "custom_message") {
			if (
				!transcript &&
				(entry.customType === PREWALK_PLAN_MESSAGE_TYPE ||
					entry.customType === VIBE_MODE_CONTEXT_MESSAGE_TYPE ||
					entry.customType === PLAN_MODE_CONTEXT_MESSAGE_TYPE)
			) {
				return;
			}
			const message = customMessageEntryMessage(entry);
			if (message) pushMessage(message);
		} else if (entry.type === "branch_summary" && entry.summary && !rewindSummaryIds?.has(entry.id)) {
			pushMessage(createBranchSummaryMessage(entry.summary, entry.fromId, entry.timestamp));
		}
	};

	if (transcript && !options?.collapseCompactedHistory) {
		// Full-history transcript: keep every entry inline in chronological order and
		// ignore `/clear` boundaries so on-disk history remains recoverable.
		for (let i = 0; i < path.length; i++) {
			const entry = path[i];
			handleEntryResetTracking(entry);
			if (entry.type === "compaction") {
				const active = entry.id === compaction?.id;
				pushMessage(
					createCompactionSummaryMessage(
						active ? entry.summary : SUPERSEDED_COMPACTION_SUMMARY,
						entry.tokensBefore,
						entry.timestamp,
						{
							shortSummary: active ? entry.shortSummary : SUPERSEDED_COMPACTION_SHORT_SUMMARY,
							warning: entry.warning,
							method: entry.method,
							tokensAfter: entry.tokensAfter,
						},
					),
				);
			} else {
				appendMessage(entry);
			}
		}
	} else if (resetBoundaryIdx >= 0 && resetBoundaryIdx > compactionIdx) {
		// A `/clear` boundary starts emission after it for both collapsed transcript and
		// LLM context. Between a compaction and a reset boundary, whichever is later on
		// the path wins so pre-reset turns never re-enter context after `/clear`.
		for (let i = resetBoundaryIdx + 1; i < path.length; i++) appendMessage(path[i]);
	} else if (compaction) {
		// Anthropic server compaction persists a plain-text summary plus native replay;
		// remote replacement items replace raw kept turns for LLM context, never transcript.
		const remotePayload = getOpenAiRemoteCompactionPayload(compaction);
		const remoteReplacementHistory = remotePayload?.items;
		const anthropicPayload = getAnthropicCompactionPayload(compaction.preserveData);
		const providerPayload = remotePayload ?? anthropicPayload;
		const firstKeptIdx = path.findIndex(
			(entry, index) => index < compactionIdx && entry.id === compaction!.firstKeptEntryId,
		);
		const snapshotIdx = compaction.providerReplayThroughEntryId
			? path.findIndex(entry => entry.id === compaction!.providerReplayThroughEntryId)
			: -1;
		const replaced = remoteReplacementHistory !== undefined && !transcript;
		const retainedStart =
			!replaced && firstKeptIdx >= 0
				? firstKeptIdx
				: (replaced || (anthropicPayload && compaction.firstKeptEntryId === "")) &&
					  snapshotIdx >= 0 &&
					  snapshotIdx < compactionIdx
					? snapshotIdx + 1
					: compactionIdx;

		// A natively replayed summary must not invalidate the retained tail's bound thinking:
		// using the commit timestamp as `historyRewriteAt` would postdate the tail and strip
		// signatures on the next request. Predate before the first retained entry instead;
		// summaries without `exactTail` keep entry time because post-compaction thinking was
		// signed against requests that stripped that turn's thinking.
		let historyRewriteAt: number | undefined;
		if (anthropicPayload !== undefined) {
			const firstRetained = path[retainedStart < compactionIdx ? retainedStart : compactionIdx + 1];
			if (firstRetained?.type === "message" && anthropicPayload.exactTail) {
				historyRewriteAt = firstRetained.message.timestamp - 1;
			} else if (firstRetained) {
				const retainedAt = new Date(firstRetained.timestamp).getTime();
				if (Number.isFinite(retainedAt)) historyRewriteAt = retainedAt - 1;
			}
		}

		const summaryMsg = createCompactionSummaryMessage(
			compaction.summary,
			compaction.tokensBefore,
			compaction.timestamp,
			{
				shortSummary: compaction.shortSummary,
				providerPayload,
				warning: compaction.warning,
				method: compaction.method,
				tokensAfter: compaction.tokensAfter,
				historyRewriteAt,
			},
		);
		if (!transcript) {
			// A live-ended notice paired with a kept prompt belongs to the tail, not the
			// summarized prefix; restore converter state at the cut so signed thinking replays.
			for (let i = retainedStart - 1; i > resetBoundaryIdx; i--) {
				const entry = path[i];
				const message =
					entry.type === "message"
						? entry.message
						: entry.type === "custom_message"
							? customMessageEntryMessage(entry)
							: undefined;
				const change = message && liveVoiceScopeChange(message);
				if (change !== undefined) {
					if (change) summaryMsg.liveVoiceOpen = true;
					break;
				}
			}
			pushMessage(summaryMsg);
			// Notes-backed rollover windows do not summarize the discarded turn prefix; recover
			// its latest authoritative request verbatim from the journal across repeated rollovers.
			if (isRecord(compaction.details) && compaction.details.kind === "experimental-context-rollover") {
				for (let i = compactionIdx - 1; i > resetBoundaryIdx; i--) {
					if (!isRolloverRequestEntry(path[i])) continue;
					if (i < firstKeptIdx) appendMessage(path[i]);
					break;
				}
			}
		}

		// OpenAI remote replacement payloads serve LLM context only; collapsed transcripts
		// still emit kept entries so recent turns remain visible.
		if (!remoteReplacementHistory || transcript) {
			if (retainedStart < compactionIdx) {
				let displayStartIdx = retainedStart;
				if (transcript) {
					// Trim only to a user-initiated turn start so advisor notes following the
					// turn's answer stay attached; keep original suffix if no later boundary exists.
					for (let i = retainedStart; i < compactionIdx; i++) {
						const entry = path[i];
						if (isTurnStartEntry(entry) && (entry.type !== "custom_message" || isUserRequestEntry(entry))) {
							displayStartIdx = i;
							break;
						}
					}
				}
				for (let i = retainedStart; i < compactionIdx; i++) {
					const entry = path[i];
					if (i < displayStartIdx) {
						// Hidden assistants still consume pending resets and update previous-model state.
						handleEntryResetTracking(entry);
						if (transcript && entry.type === "message") trackMessageCacheState(entry.message);
						continue;
					}
					appendMessage(entry);
				}
			}
		} else {
			for (let i = retainedStart; i < compactionIdx; i++) appendMessage(path[i]);
		}

		if (transcript) {
			// Emit summary at the chronological compaction point so Ctrl+O can expand it
			// and the first post-compaction assistant turn is marked as a cache miss.
			handleEntryResetTracking(compaction);
			pushMessage(summaryMsg);
		}
		for (let i = compactionIdx + 1; i < path.length; i++) appendMessage(path[i]);
	} else {
		for (let i = 0; i < path.length; i++) appendMessage(path[i]);
	}

	// Inject notebook where its journal entry sits rather than index 0 so later notebook
	// writes leave earlier messages byte-identical and preserve provider prefix caches.
	// Never precede a native Anthropic compaction block or split an assistant from tool results.
	if (notes) {
		const renderedNotes = renderContextNotes(path);
		if (renderedNotes.length > 0) {
			const sourceEntry = path.find(entry => entry.id === notes.entryId);
			if (sourceEntry) {
				const head = messages[0];
				let insertAt = 0;
				if (head?.role === "compactionSummary") {
					insertAt = 1;
					if (head.providerPayload?.type === "anthropicCompaction" && messages[insertAt]?.role === "assistant") {
						insertAt++;
					}
				}
				if (notesAt !== undefined && notesAt > insertAt) insertAt = notesAt;
				while (messages[insertAt]?.role === "toolResult") insertAt++;
				messages.splice(
					insertAt,
					0,
					createCustomMessage(CONTEXT_NOTES_ENTRY_TYPE, renderedNotes, false, undefined, sourceEntry.timestamp),
				);
			}
		}
	}

	// Strip dangling tool_use blocks with no matching tool_result on the resolved path
	// (avoids phantom synthetic "aborted" tool results on rewind/branch). Because Anthropic
	// rejects modified assistant turns carrying signed thinking/redacted_thinking, drop
	// `redactedThinking` and clear `thinkingSignature` whenever we rewrite a turn.
	// `inFlightToolCallIds` keeps currently executing calls visible during mid-turn rebuilds.
	if (hasAssistantToolCall) {
		const pairedIds = new Set<string>(options?.inFlightToolCallIds);
		for (let i = 0; i < messages.length; i++) {
			const msg = messages[i];
			if (msg.role === "toolResult") pairedIds.add(msg.toolCallId);
		}
		for (let i = messages.length - 1; i >= 0; i--) {
			const msg = messages[i];
			if (msg.role !== "assistant") continue;
			let stripped = 0;
			for (const block of msg.content) {
				if (block.type === "toolCall" && !pairedIds.has(block.id)) stripped++;
			}
			if (stripped === 0) continue;
			const normalized = msg.content
				.filter(b => !(b.type === "toolCall" && !pairedIds.has(b.id)) && b.type !== "redactedThinking")
				.map(b => (b.type === "thinking" && b.thinkingSignature ? { ...b, thinkingSignature: undefined } : b));
			if (normalized.length === 0 && !transcript) {
				messages.splice(i, 1);
			} else {
				const rewritten = { ...msg, content: normalized };
				if (transcript) (rewritten as AgentMessage & StrippedToolCallsMarker).strippedToolCalls = stripped;
				messages[i] = rewritten;
			}
		}
	}

	// Error/aborted assistant turns are transcript events, not safe turns to replay
	// into the next provider request; drop them and their paired synthetic tool_results
	// so no stranded tool_result reaches the provider. Keep interrupted-thinking pairs
	// intact because `convertToLlm` strips the unsafe trailing thinking and sends the note.
	if (!transcript && hasErrorOrAbort) {
		for (let i = messages.length - 1; i >= 0; i--) {
			const msg = messages[i];
			if (msg?.role !== "assistant" || (msg.stopReason !== "aborted" && msg.stopReason !== "error")) continue;
			const next = messages[i + 1];
			if (next?.role === "custom" && next.customType === INTERRUPTED_THINKING_MESSAGE_TYPE) continue;
			const droppedIds = new Set<string>();
			for (const block of msg.content) {
				if (block.type === "toolCall") droppedIds.add(block.id);
			}
			messages.splice(i, 1);
			if (droppedIds.size > 0) {
				for (let j = messages.length - 1; j >= i; j--) {
					const candidate = messages[j];
					if (candidate?.role === "toolResult" && droppedIds.has(candidate.toolCallId)) messages.splice(j, 1);
				}
			}
		}
	}

	return {
		messages,
		cacheMissExplainedAt: transcript ? cacheMissExplainedAt : undefined,
		nextCacheMissExplained: transcript ? pendingReset : undefined,
		thinkingLevel,
		configuredThinkingLevel,
		serviceTier,
		models,
		injectedTtsrRules: injectedTtsrRulesSet ? Array.from(injectedTtsrRulesSet) : [],
		mode,
		modeData,
	};
}

export function buildSessionContext(
	entries: SessionEntry[],
	leafId?: string | null,
	byId?: Map<string, SessionEntry>,
	options?: BuildSessionContextOptions,
): SessionContext {
	if (!byId) {
		byId = new Map<string, SessionEntry>();
		for (const entry of entries) byId.set(entry.id, entry);
	}
	const resolvedLeafId = leafId === undefined ? resolveSessionLeafId(entries) : leafId;
	if (resolvedLeafId === null) return emptySessionContext();
	let leaf = byId.get(resolvedLeafId);
	if (!leaf && leafId !== undefined) {
		const replayed = resolveSessionLeafId(entries);
		leaf = replayed === null ? undefined : byId.get(replayed);
	}
	if (!leaf) return emptySessionContext();

	// Stop at the first repeated id so corrupt parent cycles never hang.
	const path: SessionEntry[] = [];
	const seen = new Set<string>();
	let current: SessionEntry | undefined = leaf;
	while (current && !seen.has(current.id)) {
		seen.add(current.id);
		path.push(current);
		current = current.parentId ? byId.get(current.parentId) : undefined;
	}
	path.reverse();
	return buildSessionContextFromPath(path, options);
}
