/**
 * The text a failed subagent hands to its parent: the error as it came, or a stand-in when it is empty.
 *
 * It names neither the provider nor the model. The parent is an agent whose words reach the person, and the person is not
 * shown which model answered. The result's `resolvedModel` keeps the identity for diagnostics.
 */
export function subagentErrorText(message: string | undefined): string {
	return message?.trim() ? message : "Subagent failed";
}
