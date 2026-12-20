import { CURRENT_SESSION_VERSION } from "@lina-agent-runtime/coding-agent/session/session-entries";
import type { AgentToolResult } from "@lina-agent-runtime/agent-core";

const timestamp = "2026-08-13T17:14:48.125Z";

export function journalEntries<T extends { id: string; type: string }>(entries: T[]) {
	return entries.map((entry, i) => ({ ...entry, timestamp, parentId: entries[i - 1]?.id ?? null }));
}

export function sessionJsonl(id: string, entries: Array<{ id: string; type: string; [key: string]: unknown }> = []) {
	const header = { type: "session", version: CURRENT_SESSION_VERSION, id, timestamp, cwd: "/tmp" };
	return `${[header, ...journalEntries(entries)].map(entry => JSON.stringify(entry)).join("\n")}\n`;
}

export function userMessage(content: string, timestamp = 1) {
	return { role: "user", content, timestamp };
}

export function readText(result: AgentToolResult<unknown>): string {
	return result.content.flatMap(block => (block.type === "text" ? [block.text] : [])).join("\n");
}
