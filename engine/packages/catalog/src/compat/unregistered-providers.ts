/**
 * Providers LINA does not register (#98). Each is reachable only through a subscription
 * sign-in or by posing as another vendor's client; LINA reaches models only through its
 * gateway (base URL + key). The auth table, the env-key table and ModelRegistry's discovery skip
 * them, so no login, env key or discovery reaches them. Their catalog entries and bundled model
 * rows stay as inert data: model policy resolves them as upstream does, and `gen:models` keeps
 * their seed and previous-snapshot rows (it only stops fetching their catalogs).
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
