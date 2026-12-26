import { computeContextBreakdown, type ContextBreakdown } from "./context-usage";
import type { AgentSession } from "./agent-session";
import { resolveModelCompactionSettings } from "./model-compaction-threshold";

/** Read host settings into the context breakdown. */
export function computeSessionContextBreakdown(session: AgentSession): ContextBreakdown {
	return computeContextBreakdown(session, {
		compaction: resolveModelCompactionSettings(session.settings, session.model),
		sourceRevision: session.settings.revision,
	});
}
