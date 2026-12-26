/**
 * Claude Code wire-marker constants kept in a leaf module so consumers outside
 * `providers/anthropic` (`anthropic-identity.ts`, tests) avoid importing the heavy provider module.
 */

export function getClaudeCodeVersion(): string {
	return process.env.PI_AI_CLAUDE_CODE_VERSION || "2.1.336";
}

/** Prefix used to isolate custom Anthropic OAuth tools from built-in tools. */
export const claudeToolPrefix: string = "_";
/** Opening of Claude Code's billing system block; skipped when comparing `system` across requests. */
export const claudeBillingHeaderPrefix = "x-anthropic-billing-header:";
/** Identity block prepended by Claude Code's CLI runtime. */
export const claudeCodeSystemInstruction = "You are Claude Code, Anthropic's official CLI for Claude.";
