/**
 * Cache-coherence seams for token estimation and LLM conversion:
 * settled assistants cache by identity; in-place mutations bump a symbol tag.
 */
import type { AssistantMessage } from "@lina-agent-runtime/ai";
import type { AgentMessage } from "../types";

const externalInvalidators = new Set<(message: AgentMessage) => void>();
const kEstimateVersion = Symbol("omp.messageEstimateVersion");

type VersionedMessage = AgentMessage & { [kEstimateVersion]?: number };

export function registerMessageCacheInvalidator(invalidate: (message: AgentMessage) => void): () => void {
	externalInvalidators.add(invalidate);
	return () => {
		externalInvalidators.delete(invalidate);
	};
}

export function messageEstimateVersion(message: AgentMessage): number {
	return (message as VersionedMessage)[kEstimateVersion] ?? 0;
}

export function isEstimateCacheable(message: AgentMessage): boolean {
	if (message.role !== "assistant") return true;
	const a = message as AssistantMessage;
	return a.stopReason !== "aborted" && a.stopReason !== "error" && a.usage != null && a.usage.totalTokens > 0;
}

export function invalidateMessageCache(message: AgentMessage): void {
	const v = message as VersionedMessage;
	v[kEstimateVersion] = ((v[kEstimateVersion] ?? 0) + 1) | 0;
	for (const invalidate of externalInvalidators) invalidate(message);
}
