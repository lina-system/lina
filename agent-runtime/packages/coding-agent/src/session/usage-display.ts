/** Human-readable quota scope for a normalized saved-reset window ID. */
export function formatUsageResetWindow(windowId: string): string {
	switch (windowId) {
		case "anthropic:5h":
			return "Claude 5h";
		case "anthropic:7d":
			return "Claude weekly";
		case "anthropic:7d:opus":
			return "Claude Opus weekly";
		case "anthropic:7d:sonnet":
			return "Claude Sonnet weekly";
		case "anthropic:7d:fable":
			return "Claude Fable weekly";
		default:
			return windowId;
	}
}
