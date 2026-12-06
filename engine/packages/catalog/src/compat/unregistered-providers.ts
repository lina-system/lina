/**
 * Providers LINA does not register (#98). Each is reachable only through a subscription
 * sign-in or by posing as another vendor's client; LINA reaches models only through its
 * gateway (base URL + key). The auth and catalog-provider tables skip them, so no login, env key
 * or discovery reaches them; their bundled model rows stay as inert catalog data.
 */
export const UNREGISTERED_PROVIDERS: ReadonlySet<string> = new Set([
	"antigravity-cli",
	"cursor",
	"devin",
	"devin-cli",
	"devin-windsurf",
	"factory-droid",
	"github-copilot",
	"gitlab-duo",
	"gitlab-duo-agent",
	"kiro",
	"openai-codex",
	"openai-codex-device",
	"xai-oauth",
]);
